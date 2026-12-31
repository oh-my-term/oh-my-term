use std::collections::BTreeMap;
use std::io::{ErrorKind, Write};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use omt_common::models::LegacySessionMetadata;
use omtc_lib::{holder::HolderMessage, uds_client};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

const ROW_LIMIT: usize = 512;
const PAGE_SIZE: usize = 128;
const RESERVATION_MS: u64 = 120_000;
// Must strictly exceed pty-holder's RECENTLY_EXITED_TTL_MIN (60 min) plus
// process exit latency so a deleted session's tombstone never expires while
// the holder is still reporting its exit record.
const TOMBSTONE_MS: u64 = 7_200_000;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    #[default]
    Starting,
    Running,
    Exited,
    Lost,
    Deleted,
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Session {
    id: String,
    name: String,
    group_name: String,
    cmd: String,
    pid: u32,
    status: Status,
    exit_code: Option<i32>,
    #[serde(default)]
    pending: bool,
    #[serde(default)]
    activity_completed_unread: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    activity_active: Option<bool>,
    created_ms: u64,
    updated_ms: u64,
    #[serde(default, skip_serializing_if = "is_false")]
    kill_pending: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    named: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    imported: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agent_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agent_state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    acp_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    color_scheme: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "is_false")]
    color_scheme_explicit: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    keep_alive: bool,
    #[serde(default, skip_serializing_if = "is_zero")]
    acp_name_rev: u64,
}

fn is_false(value: &bool) -> bool {
    !value
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Deserialize::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Operation {
    List {
        after: String,
    },
    Reserve {
        id: String,
        name: String,
        group_name: String,
        #[serde(default)]
        session_kind: Option<String>,
        #[serde(default)]
        agent_id: Option<String>,
        #[serde(default)]
        agent_name: Option<String>,
        #[serde(default)]
        cwd: Option<String>,
    },
    Patch {
        id: String,
        name: Option<String>,
        group_name: Option<String>,
        pending: Option<bool>,
        acknowledge_activity: Option<bool>,
        #[serde(default, deserialize_with = "deserialize_double_option")]
        color_scheme: Option<Option<serde_json::Value>>,
        #[serde(default)]
        keep_alive: Option<bool>,
    },
    Delete {
        id: String,
    },
    RenameDevice {
        name: String,
    },
    SetDeviceColorScheme {
        color_scheme: serde_json::Value,
    },
    SetAcpPolicy {
        #[serde(default)]
        idle_sleep_secs: Option<u64>,
        #[serde(default)]
        memory_budget_pct: Option<u8>,
        #[serde(default)]
        max_auto_retries: Option<i32>,
        #[serde(default)]
        permission_mode: Option<String>,
        #[serde(default)]
        default_cwd: Option<String>,
        #[serde(default)]
        use_last_selection: Option<bool>,
        #[serde(default)]
        agent_proxy: Option<BTreeMap<String, bool>>,
        #[serde(default)]
        agent_defaults: Option<BTreeMap<String, crate::acp_policy::AcpAgentSelection>>,
        #[serde(default)]
        last_selections: Option<BTreeMap<String, crate::acp_policy::AcpAgentSelection>>,
        #[serde(default)]
        known_models: Option<BTreeMap<String, Vec<crate::acp_policy::AcpKnownModel>>>,
    },
    ListDir {
        #[serde(default)]
        path: String,
    },
    CreateDir {
        #[serde(default)]
        parent: String,
        name: String,
    },
    RepairAcpAdapter { agent_id: String },
    ListAcpSessions {
        agent_id: String,
        #[serde(default)]
        cwd: Option<String>,
        #[serde(default)]
        cursor: Option<String>,
        #[serde(default)]
        force_refresh: bool,
    },
    AcpHandoffInfo {
        session_id: String,
    },
    UpgradeOmtc {
        #[serde(default)]
        release_host: Option<String>,
        #[serde(default)]
        version: Option<String>,
    },
    AgentResources { request: crate::agent_resources::Request },
    ListLlmProvidersDetail,
    UpsertLlmProvider {
        provider: crate::llm_proxy::UpsertLlmProviderInput,
    },
    DeleteLlmProvider {
        id: String,
    },
    TestLlmProvider {
        #[serde(default)]
        id: Option<String>,
        protocol: String,
        base_url: String,
        #[serde(default)]
        api_key: Option<String>,
        #[serde(default)]
        model: Option<String>,
    },
    ExportLlmProviders {
        #[serde(default)]
        ids: Vec<String>,
    },
    ImportLlmProviders {
        providers: Vec<crate::llm_proxy::LlmProviderConfig>,
        #[serde(default = "default_true_flag")]
        overwrite: bool,
    },
}

fn default_true_flag() -> bool {
    true
}

#[derive(Serialize)]
pub(crate) struct CatalogUpgradeResult {
    job: String,
    started: bool,
    current_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct CatalogDirEntry {
    name: String,
    path: String,
    is_dir: bool,
}

#[derive(Serialize)]
pub(crate) struct CatalogDirListing {
    #[cfg(windows)]
    drives: Vec<String>,
    cwd: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent: Option<String>,
    entries: Vec<CatalogDirEntry>,
}

#[derive(Default, Serialize)]
pub(crate) struct CatalogPage {
    sessions: Vec<Session>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next: Option<String>,
    device_name: String,
    device_name_explicit: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    client_os: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    client_version: String,
    device_color_scheme: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "is_false")]
    device_color_scheme_explicit: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    acp_agents: Vec<crate::acp_registry::AcpAgentPublicInfo>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    llm_providers: Vec<crate::llm_proxy::LlmProviderPublicInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dir_listing: Option<CatalogDirListing>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    acp_repair: Option<crate::acp::npx_repair::Outcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    acp_sessions: Option<crate::acp::AcpSessionListPage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    acp_handoff_info: Option<crate::acp::AcpHandoffInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    acp_policy: Option<crate::acp_policy::AcpPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    acp_memory_stats: Option<crate::acp_policy::AcpMemoryStats>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    upgrade_result: Option<CatalogUpgradeResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agent_resources: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    llm_providers_detail: Option<Vec<crate::llm_proxy::LlmProviderDetailInfo>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    llm_test_result: Option<crate::llm_proxy::LlmProviderTestResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    llm_providers_export: Option<Vec<crate::llm_proxy::LlmProviderConfig>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    llm_import_count: Option<usize>,
}

pub(crate) mod remote_upgrade;
use remote_upgrade::*;
mod directory_picker;
use directory_picker::*;
mod preferences;
pub(crate) use preferences::*;
mod ownership;
pub(crate) use ownership::*;
mod session_changes;
use session_changes::*;

use crate::device_paths::display_directory;
use crate::acp::SessionIndex;

pub(crate) struct Catalog {
    path: PathBuf,
    socket: String,
    state: Mutex<BTreeMap<String, Session>>,
    changes: tokio::sync::broadcast::Sender<u64>,
    change_seq: std::sync::atomic::AtomicU64,
    acp_manager: OnceLock<Arc<crate::acp::AcpManager>>,
}

impl SessionIndex for Catalog {
    fn acp_store_dir(&self) -> PathBuf {
        self.path.with_file_name("acp-sessions")
    }

    fn acp_policy_path(&self) -> PathBuf {
        self.path.with_file_name("acp-policy.json")
    }

    fn acp_rehydratable_ids(&self) -> Vec<String> {
        let Ok(rows) = self.read_disk_rows() else {
            return Vec::new();
        };
        rows.values()
            .filter(|r| {
                r.status != Status::Deleted && r.session_kind.as_deref() == Some("acp")
            })
            .map(|r| r.id.clone())
            .collect()
    }

    fn acp_row_metadata(
        &self,
        sid: &str,
    ) -> Option<(String, String, String, Option<String>, bool)> {
        let rows = self.read_disk_rows().ok()?;
        let row = rows.get(sid)?;
        if row.status == Status::Deleted || row.session_kind.as_deref() != Some("acp") {
            return None;
        }
        let agent_id = row
            .agent_id
            .clone()
            .or_else(|| row.cmd.strip_prefix("acp:").map(String::from))?;
        let cwd = row.cwd.clone().unwrap_or_default();
        let is_exited = row.status == Status::Exited;
        Some((row.name.clone(), agent_id, cwd, row.acp_session_id.clone(), is_exited))
    }

    fn is_deleted_on_disk(&self, sid: &str) -> bool {
        self.read_disk_rows()
            .ok()
            .and_then(|rows| rows.get(sid).map(|r| r.status == Status::Deleted))
            .unwrap_or(false)
    }

    fn deleted_session_ids(&self) -> std::collections::HashSet<String> {
        self.read_disk_rows()
            .ok()
            .map(|rows| {
                rows.into_iter()
                    .filter(|(_, r)| r.status == Status::Deleted)
                    .map(|(id, _)| id)
                    .collect()
            })
            .unwrap_or_default()
    }

    fn notify_changed(&self) {
        let seq = self
            .change_seq
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        let _ = self.changes.send(seq);
    }
}

impl Catalog {
    pub(crate) fn open() -> Result<Self, String> {
        let path = omtc_lib::config::ClientConfig::default_config_path()
            .with_file_name("device-sessions.json");
        let rows = match std::fs::read(&path) {
            Ok(data) => serde_json::from_slice(&data)
                .map_err(|error| format!("reading device session catalog: {error}"))?,
            Err(error) if error.kind() == ErrorKind::NotFound => BTreeMap::new(),
            Err(error) => return Err(format!("reading device session catalog: {error}")),
        };
        let (changes, _) = tokio::sync::broadcast::channel(16);
        Ok(Self {
            path,
            socket: omtc_lib::holder::holder_socket_path()
                .to_string_lossy()
                .into_owned(),
            state: Mutex::new(rows),
            changes,
            change_seq: std::sync::atomic::AtomicU64::new(0),
            acp_manager: OnceLock::new(),
        })
    }

    pub(crate) fn set_acp_manager(&self, manager: Arc<crate::acp::AcpManager>) {
        let _ = self.acp_manager.set(manager);
    }

    pub(crate) fn acp_manager(&self) -> Option<&Arc<crate::acp::AcpManager>> {
        self.acp_manager.get()
    }

    pub(crate) fn subscribe(&self) -> tokio::sync::broadcast::Receiver<u64> {
        self.changes.subscribe()
    }

    fn lock_disk(&self) -> Result<std::fs::File, String> {
        use fs2::FileExt;
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("creating {}: {error}", parent.display()))?;
        }
        let lock_path = self.path.with_extension("lock");
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
            .map_err(|error| format!("opening {}: {error}", lock_path.display()))?;
        file.lock_exclusive()
            .map_err(|error| format!("locking {}: {error}", lock_path.display()))?;
        Ok(file)
    }

    fn read_disk_rows(&self) -> Result<BTreeMap<String, Session>, String> {
        match std::fs::read(&self.path) {
            Ok(data) => serde_json::from_slice(&data)
                .map_err(|error| format!("reading device session catalog: {error}")),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(error) => Err(format!("reading device session catalog: {error}")),
        }
    }

    pub(crate) async fn reload(&self) -> Result<(), String> {
        let mut current = self.state.lock().await;
        let _disk_lock = self.lock_disk()?;
        *current = self.read_disk_rows()?;
        Ok(())
    }

    fn save(&self, rows: &BTreeMap<String, Session>) -> Result<(), String> {
        let parent = self.path.parent().ok_or("catalog path has no parent")?;
        let mut file =
            tempfile::NamedTempFile::new_in(parent).map_err(|error| error.to_string())?;
        serde_json::to_writer(&mut file, rows).map_err(|error| error.to_string())?;
        file.flush()
            .and_then(|()| file.as_file().sync_all())
            .map_err(|error| error.to_string())?;
        file.persist(&self.path)
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    async fn list_holder_sessions(
        &self,
    ) -> Result<(Vec<omtc_lib::holder::SessionInfo>, Vec<omt_common::reconcile::ExitRecord>), String>
    {
        let endpoint = uds_client::HolderEndpoint::read(&self.socket)?;
        let trust = crate::runtime::holder_trust_at(&endpoint);
        uds_client::list_sessions_with_trust(&self.socket, &endpoint, false, &trust).await
    }

    async fn connect_holder_with_runtime_trust<F>(
        &self,
        on_message: F,
    ) -> Result<(uds_client::HolderSender, tokio::task::JoinHandle<()>), String>
    where
        F: Fn(HolderMessage) + Send + Sync + 'static,
    {
        let endpoint = uds_client::HolderEndpoint::read(&self.socket)?;
        let trust = crate::runtime::holder_trust_at(&endpoint);
        uds_client::connect_holder_with_trust(&self.socket, &endpoint, on_message, false, &trust)
            .await
    }

    pub(crate) async fn request(&self, data: &str) -> Result<CatalogPage, String> {
        let operation = if data.is_empty() {
            None
        } else {
            if data.len() > 65_536 {
                return Err("catalog operation is too large".into());
            }
            Some(serde_json::from_str::<Operation>(data).map_err(|_| "invalid catalog operation")?)
        };
        // Handle `ListDir` off the catalog/disk locks via `spawn_blocking` so slow
        // filesystems never stall device session listing or mutations.
        if let Some(Operation::ListDir { path }) = operation {
            let name_path = self.path.with_file_name("device-name");
            let (dir_listing, (device_name, device_name_explicit)) = tokio::task::spawn_blocking(move || {
                let listing = list_directory_for_picker(&path)?;
                let device_name = read_device_name_at(&name_path);
                Ok::<_, String>((listing, device_name))
            })
            .await
            .map_err(|e| format!("directory listing task failed: {e}"))??;
            return Ok(CatalogPage {
                sessions: Vec::new(),
                next: None,
                device_name,
                device_name_explicit,
                client_os: std::env::consts::OS.to_string(),
                client_version: omt_common::version::CLIENT_BUILD.to_string(),
                device_color_scheme: None,
                device_color_scheme_explicit: false,
                acp_agents: Vec::new(),
                llm_providers: Vec::new(),
                dir_listing: Some(dir_listing),
                acp_repair: None,
                acp_sessions: None,
                acp_handoff_info: None,
                acp_policy: None,
                acp_memory_stats: None,
                upgrade_result: None,
                agent_resources: None,
                llm_providers_detail: None,
                llm_test_result: None,
                llm_providers_export: None,
                llm_import_count: None,
            });
        }
        if let Some(Operation::CreateDir { parent, name }) = operation {
            let name_path = self.path.with_file_name("device-name");
            let (dir_listing, (device_name, device_name_explicit)) =
                tokio::task::spawn_blocking(move || {
                    let listing = create_directory_for_picker(&parent, &name)?;
                    let device_name = read_device_name_at(&name_path);
                    Ok::<_, String>((listing, device_name))
                })
                .await
                .map_err(|e| format!("directory creation task failed: {e}"))??;
            return Ok(CatalogPage {
                device_name,
                device_name_explicit,
                client_os: std::env::consts::OS.to_string(),
                client_version: omt_common::version::CLIENT_BUILD.to_string(),
                dir_listing: Some(dir_listing),
                ..Default::default()
            });
        }
        if let Some(Operation::UpgradeOmtc {
            release_host,
            version,
        }) = operation
        {
            let options = parse_remote_upgrade_options(
                release_host.as_deref(),
                version.as_deref(),
            )?;
            let name_path = self.path.with_file_name("device-name");
            let data_dir = self
                .path
                .parent()
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("."));
            let (upgrade_result, (device_name, device_name_explicit)) =
                tokio::task::spawn_blocking(move || {
                    let result = spawn_detached_omtc_upgrade(&data_dir, &options)?;
                    let device_name = read_device_name_at(&name_path);
                    Ok::<_, String>((result, device_name))
                })
                .await
                .map_err(|e| format!("upgrade task failed: {e}"))??;
            return Ok(CatalogPage {
                sessions: Vec::new(),
                next: None,
                device_name,
                device_name_explicit,
                client_os: std::env::consts::OS.to_string(),
                client_version: crate::current_client_version(),
                device_color_scheme: None,
                device_color_scheme_explicit: false,
                acp_agents: Vec::new(),
                llm_providers: Vec::new(),
                dir_listing: None,
                acp_repair: None,
                acp_sessions: None,
                acp_handoff_info: None,
                acp_policy: None,
                acp_memory_stats: None,
                upgrade_result: Some(upgrade_result),
                agent_resources: None,
                llm_providers_detail: None,
                llm_test_result: None,
                llm_providers_export: None,
                llm_import_count: None,
            });
        }
        if let Some(Operation::AgentResources { request }) = operation {
            let result = crate::agent_resources::handle(request).await;
            let (device_name, device_name_explicit) = read_device_name_at(&self.path.with_file_name("device-name"));
            return Ok(CatalogPage {
                device_name,
                device_name_explicit,
                client_os: std::env::consts::OS.to_string(),
                client_version: crate::current_client_version(),
                agent_resources: Some(result),
                ..Default::default()
            });
        }
        if let Some(Operation::ListLlmProvidersDetail) = operation {
            let name_path = self.path.with_file_name("device-name");
            let ((device_name, device_name_explicit), details, public_list) =
                tokio::task::spawn_blocking(move || {
                    let device_name = read_device_name_at(&name_path);
                    let details = crate::llm_proxy::discover_detail_providers();
                    let public_list = crate::llm_proxy::discover_public_providers();
                    (device_name, details, public_list)
                })
                .await
                .map_err(|e| format!("list LLM providers task failed: {e}"))?;
            return Ok(CatalogPage {
                sessions: Vec::new(),
                next: None,
                device_name,
                device_name_explicit,
                client_os: std::env::consts::OS.to_string(),
                client_version: omt_common::version::CLIENT_BUILD.to_string(),
                device_color_scheme: None,
                device_color_scheme_explicit: false,
                acp_agents: Vec::new(),
                llm_providers: public_list,
                dir_listing: None,
                acp_repair: None,
                acp_sessions: None,
                acp_handoff_info: None,
                acp_policy: None,
                acp_memory_stats: None,
                upgrade_result: None,
                agent_resources: None,
                llm_providers_detail: Some(details),
                llm_test_result: None,
                llm_providers_export: None,
                llm_import_count: None,
            });
        }
        if let Some(Operation::UpsertLlmProvider { provider }) = operation {
            let name_path = self.path.with_file_name("device-name");
            let ((device_name, device_name_explicit), details, public_list) =
                tokio::task::spawn_blocking(move || {
                    let path = crate::llm_proxy::default_providers_path();
                    crate::llm_proxy::upsert_provider_at(&path, provider)?;
                    let device_name = read_device_name_at(&name_path);
                    let details = crate::llm_proxy::discover_detail_providers();
                    let public_list = crate::llm_proxy::discover_public_providers();
                    Ok::<_, String>((device_name, details, public_list))
                })
                .await
                .map_err(|e| format!("save LLM provider task failed: {e}"))??;
            self.notify_changed();
            return Ok(CatalogPage {
                sessions: Vec::new(),
                next: None,
                device_name,
                device_name_explicit,
                client_os: std::env::consts::OS.to_string(),
                client_version: omt_common::version::CLIENT_BUILD.to_string(),
                device_color_scheme: None,
                device_color_scheme_explicit: false,
                acp_agents: Vec::new(),
                llm_providers: public_list,
                dir_listing: None,
                acp_repair: None,
                acp_sessions: None,
                acp_handoff_info: None,
                acp_policy: None,
                acp_memory_stats: None,
                upgrade_result: None,
                agent_resources: None,
                llm_providers_detail: Some(details),
                llm_test_result: None,
                llm_providers_export: None,
                llm_import_count: None,
            });
        }
        if let Some(Operation::DeleteLlmProvider { id }) = operation {
            let name_path = self.path.with_file_name("device-name");
            let ((device_name, device_name_explicit), details, public_list) =
                tokio::task::spawn_blocking(move || {
                    let path = crate::llm_proxy::default_providers_path();
                    crate::llm_proxy::delete_provider_at(&path, &id)?;
                    let device_name = read_device_name_at(&name_path);
                    let details = crate::llm_proxy::discover_detail_providers();
                    let public_list = crate::llm_proxy::discover_public_providers();
                    Ok::<_, String>((device_name, details, public_list))
                })
                .await
                .map_err(|e| format!("delete LLM provider task failed: {e}"))??;
            self.notify_changed();
            return Ok(CatalogPage {
                sessions: Vec::new(),
                next: None,
                device_name,
                device_name_explicit,
                client_os: std::env::consts::OS.to_string(),
                client_version: omt_common::version::CLIENT_BUILD.to_string(),
                device_color_scheme: None,
                device_color_scheme_explicit: false,
                acp_agents: Vec::new(),
                llm_providers: public_list,
                dir_listing: None,
                acp_repair: None,
                acp_sessions: None,
                acp_handoff_info: None,
                acp_policy: None,
                acp_memory_stats: None,
                upgrade_result: None,
                agent_resources: None,
                llm_providers_detail: Some(details),
                llm_test_result: None,
                llm_providers_export: None,
                llm_import_count: None,
            });
        }
        if let Some(Operation::TestLlmProvider {
            id,
            protocol,
            base_url,
            api_key,
            model,
        }) = operation
        {
            let name_path = self.path.with_file_name("device-name");
            let (device_name, device_name_explicit) = read_device_name_at(&name_path);
            let test_res = crate::llm_proxy::test_provider_connection(
                id.as_deref(),
                &protocol,
                &base_url,
                api_key.as_deref(),
                model.as_deref(),
            )
            .await?;
            return Ok(CatalogPage {
                sessions: Vec::new(),
                next: None,
                device_name,
                device_name_explicit,
                client_os: std::env::consts::OS.to_string(),
                client_version: omt_common::version::CLIENT_BUILD.to_string(),
                device_color_scheme: None,
                device_color_scheme_explicit: false,
                acp_agents: Vec::new(),
                llm_providers: Vec::new(),
                dir_listing: None,
                acp_repair: None,
                acp_sessions: None,
                acp_handoff_info: None,
                acp_policy: None,
                acp_memory_stats: None,
                upgrade_result: None,
                agent_resources: None,
                llm_providers_detail: None,
                llm_test_result: Some(test_res),
                llm_providers_export: None,
                llm_import_count: None,
            });
        }
        if let Some(Operation::ExportLlmProviders { ids }) = operation {
            let name_path = self.path.with_file_name("device-name");
            let ((device_name, device_name_explicit), exported) =
                tokio::task::spawn_blocking(move || {
                    let path = crate::llm_proxy::default_providers_path();
                    let device_name = read_device_name_at(&name_path);
                    let exported = crate::llm_proxy::export_providers_at(&path, &ids);
                    (device_name, exported)
                })
                .await
                .map_err(|e| format!("export LLM providers task failed: {e}"))?;
            return Ok(CatalogPage {
                sessions: Vec::new(),
                next: None,
                device_name,
                device_name_explicit,
                client_os: std::env::consts::OS.to_string(),
                client_version: omt_common::version::CLIENT_BUILD.to_string(),
                device_color_scheme: None,
                device_color_scheme_explicit: false,
                acp_agents: Vec::new(),
                llm_providers: Vec::new(),
                dir_listing: None,
                acp_repair: None,
                acp_sessions: None,
                acp_handoff_info: None,
                acp_policy: None,
                acp_memory_stats: None,
                upgrade_result: None,
                agent_resources: None,
                llm_providers_detail: None,
                llm_test_result: None,
                llm_providers_export: Some(exported),
                llm_import_count: None,
            });
        }
        if let Some(Operation::ImportLlmProviders {
            providers,
            overwrite,
        }) = operation
        {
            let name_path = self.path.with_file_name("device-name");
            let ((device_name, device_name_explicit), count, details, public_list) =
                tokio::task::spawn_blocking(move || {
                    let path = crate::llm_proxy::default_providers_path();
                    let count = crate::llm_proxy::import_providers_at(&path, providers, overwrite)?;
                    let device_name = read_device_name_at(&name_path);
                    let details = crate::llm_proxy::discover_detail_providers();
                    let public_list = crate::llm_proxy::discover_public_providers();
                    Ok::<_, String>((device_name, count, details, public_list))
                })
                .await
                .map_err(|e| format!("import LLM providers task failed: {e}"))??;
            self.notify_changed();
            return Ok(CatalogPage {
                sessions: Vec::new(),
                next: None,
                device_name,
                device_name_explicit,
                client_os: std::env::consts::OS.to_string(),
                client_version: omt_common::version::CLIENT_BUILD.to_string(),
                device_color_scheme: None,
                device_color_scheme_explicit: false,
                acp_agents: Vec::new(),
                llm_providers: public_list,
                dir_listing: None,
                acp_repair: None,
                acp_sessions: None,
                acp_handoff_info: None,
                acp_policy: None,
                acp_memory_stats: None,
                upgrade_result: None,
                agent_resources: None,
                llm_providers_detail: Some(details),
                llm_test_result: None,
                llm_providers_export: None,
                llm_import_count: Some(count),
            });
        }
        if let Some(Operation::RepairAcpAdapter { agent_id }) = operation {
            let outcome = crate::acp::npx_repair::repair(&agent_id).await;
            let (device_name, device_name_explicit) = read_device_name_at(&self.path.with_file_name("device-name"));
            return Ok(CatalogPage {
                device_name,
                device_name_explicit,
                client_os: std::env::consts::OS.into(),
                client_version: omt_common::version::CLIENT_BUILD.into(),
                acp_repair: Some(outcome),
                ..Default::default()
            });
        }
        if let Some(Operation::ListAcpSessions {
            agent_id,
            cwd,
            cursor,
            force_refresh,
        }) = operation
        {
            let name_path = self.path.with_file_name("device-name");
            let (device_name, device_name_explicit) = read_device_name_at(&name_path);
            let page = match self.acp_manager() {
                Some(mgr) => {
                    mgr.list_agent_sessions_with_options(
                        &agent_id,
                        cwd.as_deref(),
                        cursor.as_deref(),
                        force_refresh,
                    )
                    .await?
                }
                None => {
                    crate::acp::list_agent_sessions_ephemeral_cached(
                        &agent_id,
                        cwd.as_deref(),
                        cursor.as_deref(),
                        force_refresh,
                    )
                    .await?
                }
            };
            return Ok(CatalogPage {
                device_name,
                device_name_explicit,
                client_os: std::env::consts::OS.to_string(),
                client_version: omt_common::version::CLIENT_BUILD.to_string(),
                acp_sessions: Some(page),
                ..Default::default()
            });
        }
        if let Some(Operation::AcpHandoffInfo { session_id }) = operation {
            let name_path = self.path.with_file_name("device-name");
            let (device_name, device_name_explicit) = read_device_name_at(&name_path);
            let mgr = self
                .acp_manager()
                .cloned()
                .ok_or_else(|| "ACP manager unavailable".to_string())?;
            let sid = session_id.clone();
            let info = tokio::task::spawn_blocking(move || mgr.handoff_info(&sid))
                .await
                .map_err(|e| format!("handoff lookup failed: {e}"))??;
            return Ok(CatalogPage {
                device_name,
                device_name_explicit,
                client_os: std::env::consts::OS.to_string(),
                client_version: omt_common::version::CLIENT_BUILD.to_string(),
                acp_handoff_info: Some(info),
                ..Default::default()
            });
        }
        let mut current = self.state.lock().await;
        let (live, exits) = self.list_holder_sessions().await?;
        let _disk_lock = self.lock_disk()?;
        *current = self.read_disk_rows()?;
        let now = now_ms();
        let mut next = current.clone();
        let live_acp = self
            .acp_manager()
            .map(|mgr| mgr.live_snapshots())
            .unwrap_or_default();
        let live_acp_ids: std::collections::HashSet<&str> =
            live_acp.iter().map(|s| s.id.as_str()).collect();
        let live_ids: std::collections::HashSet<&str> =
            live.iter().map(|session| session.id.as_str()).collect();
        for session in next.values_mut() {
            let is_acp = session.session_kind.as_deref() == Some("acp");
            if session.status == Status::Running
                && !live_ids.contains(session.id.as_str())
                && !(is_acp && live_acp_ids.contains(session.id.as_str()))
            {
                if is_acp {
                    // ACP sessions are persistent conversations resumable via agent session ID;
                    // a process absence (e.g. after omtc restart or idle sleep) never marks
                    // them permanently lost/exited. Only bump `updated_ms` on an actual transition.
                    let changed = session.agent_state.as_deref() != Some("sleeping")
                        || session.activity_active != Some(false)
                        || session.pid != 0;
                    if changed {
                        session.agent_state = Some("sleeping".into());
                        session.activity_active = Some(false);
                        session.pid = 0;
                        session.updated_ms = now;
                    }
                } else {
                    session.status = Status::Lost;
                    session.updated_ms = now;
                }
            }
        }
        for acp in live_acp {
            let row = next.entry(acp.id.clone()).or_insert_with(|| Session {
                id: acp.id.clone(),
                created_ms: now,
                updated_ms: now,
                ..Session::default()
            });
            if row.status == Status::Deleted {
                row.kill_pending = true;
                continue;
            }
            let status = if acp.running {
                Status::Running
            } else {
                Status::Exited
            };
            if row.status != status {
                row.updated_ms = now;
                row.status = status;
            }
            if row.status == Status::Running {
                row.exit_code = None;
            } else if acp.exit_code.is_some() {
                row.exit_code = acp.exit_code;
            }
            if acp.synced_name_rev > row.acp_name_rev && !acp.name.is_empty() {
                if row.name != acp.name {
                    row.name = acp.name;
                    row.updated_ms = now;
                }
                row.named = true;
                row.acp_name_rev = acp.synced_name_rev;
            } else if !row.named && !acp.name.is_empty() {
                row.name = acp.name;
            }
            row.pid = acp.pid;
            row.cmd = format!("acp:{}", acp.agent_id);
            row.session_kind = Some("acp".into());
            row.agent_id = Some(acp.agent_id);
            row.agent_name = Some(acp.agent_name);
            if acp.acp_session_id.is_some() {
                row.acp_session_id = acp.acp_session_id;
            }
            if !acp.cwd.is_empty() {
                row.cwd = Some(acp.cwd);
            }
            let active = matches!(
                acp.agent_state.as_str(),
                "starting" | "resuming" | "thinking" | "running_tool" | "awaiting_permission"
            );
            if row.activity_active != Some(active) {
                row.activity_active = Some(active);
                row.updated_ms = now;
            }
            if row.agent_state.as_deref() != Some(acp.agent_state.as_str()) {
                row.agent_state = Some(acp.agent_state);
                row.updated_ms = now;
            }
            if acp.activity_completed_unread && !row.activity_completed_unread {
                row.activity_completed_unread = true;
                row.updated_ms = now;
            }
            if row.keep_alive != acp.keep_alive {
                row.keep_alive = acp.keep_alive;
                row.updated_ms = now;
            }
        }
        for session in live {
            let row = next.entry(session.id.clone()).or_insert_with(|| Session {
                id: session.id.clone(),
                created_ms: now,
                updated_ms: now,
                ..Session::default()
            });
            if row.status == Status::Deleted {
                row.kill_pending = true;
                continue;
            }
            let status = if session.running {
                Status::Running
            } else {
                Status::Exited
            };
            if row.status != status {
                row.updated_ms = now;
                row.status = status;
            }
            if row.status == Status::Running {
                row.exit_code = None;
            }
            if !row.named {
                row.name = session.name;
            }
            row.pid = session.pid;
            row.cmd = session.cmd.chars().take(512).collect();
        }
        for exit in exits {
            let Some(row) = next.get_mut(&exit.id) else {
                // Only update sessions known to the catalog; never resurrect a
                // deleted or unknown session as a blank exited ghost row.
                continue;
            };
            let updated_ms = exit.exited_at.timestamp_millis().max(0) as u64;
            if row.status != Status::Deleted && row.status != Status::Running {
                row.status = Status::Exited;
                row.exit_code = Some(exit.exit_code);
                row.updated_ms = updated_ms;
            }
        }
        next.retain(|_, row| {
            if is_ghost_exited_row(row) {
                return false;
            }
            match row.status {
                Status::Starting => now.saturating_sub(row.created_ms) < RESERVATION_MS,
                Status::Deleted => {
                    row.kill_pending || now.saturating_sub(row.updated_ms) < TOMBSTONE_MS
                }
                _ => true,
            }
        });
        let name_path = self.path.with_file_name("device-name");
        let color_path = self.path.with_file_name("device-color-scheme.json");
        let mut device_name_override: Option<String> = None;
        let mut device_color_override: Option<(Option<serde_json::Value>, bool)> = None;
        let policy_path = self.acp_policy_path();
        let mut acp_policy_override: Option<crate::acp_policy::AcpPolicy> = None;
        let mut dir_listing: Option<CatalogDirListing> = None;
        enum CatalogReturn {
            List { after: String },
            Single(String),
            Empty,
        }
        let ret_mode = match operation {
            Some(Operation::List { after }) => CatalogReturn::List { after },
            Some(Operation::RenameDevice { name }) => {
                let saved = write_device_name_at(&name_path, &name)?;
                device_name_override = Some(saved);
                self.notify_changed();
                CatalogReturn::Empty
            }
            Some(Operation::SetDeviceColorScheme { color_scheme }) => {
                let saved = write_device_color_scheme_at(&color_path, &color_scheme)?;
                device_color_override = Some((saved, true));
                self.notify_changed();
                CatalogReturn::Empty
            }
            Some(Operation::SetAcpPolicy {
                idle_sleep_secs,
                memory_budget_pct,
                max_auto_retries,
                permission_mode,
                default_cwd,
                use_last_selection,
                agent_proxy,
                agent_defaults,
                last_selections,
                known_models,
            }) => {
                let mut policy = match self.acp_manager() {
                    Some(mgr) => mgr.current_policy(),
                    None => crate::acp_policy::read_acp_policy_at(&policy_path),
                };
                if let Some(v) = idle_sleep_secs {
                    policy.idle_sleep_secs = v;
                }
                if let Some(v) = memory_budget_pct {
                    policy.memory_budget_pct = v;
                }
                if let Some(v) = max_auto_retries {
                    policy.max_auto_retries = v;
                }
                if let Some(v) = permission_mode {
                    policy.permission_mode = v;
                }
                if let Some(v) = default_cwd {
                    policy.default_cwd = v;
                }
                if let Some(v) = use_last_selection {
                    policy.use_last_selection = v;
                }
                if let Some(v) = agent_proxy {
                    policy.agent_proxy.extend(v);
                }
                if let Some(v) = agent_defaults {
                    policy.agent_defaults = v;
                }
                if let Some(v) = last_selections {
                    for (agent_id, sel) in v {
                        policy.last_selections.insert(agent_id, sel);
                    }
                }
                if let Some(v) = known_models {
                    for (agent_id, models) in v {
                        policy.known_models.insert(agent_id, models);
                    }
                }
                let saved = match self.acp_manager() {
                    Some(mgr) => mgr.set_policy(policy)?,
                    None => crate::acp_policy::write_acp_policy_at(&policy_path, policy)?,
                };
                acp_policy_override = Some(saved);
                self.notify_changed();
                CatalogReturn::Empty
            }
            Some(Operation::ListDir { path }) => {
                dir_listing = Some(list_directory_for_picker(&path)?);
                CatalogReturn::Empty
            }
            Some(Operation::CreateDir { .. })
            | Some(Operation::RepairAcpAdapter { .. })
            | Some(Operation::ListAcpSessions { .. })
            | Some(Operation::AcpHandoffInfo { .. })
            | Some(Operation::UpgradeOmtc { .. })
            | Some(Operation::AgentResources { .. })
            | Some(Operation::ListLlmProvidersDetail)
            | Some(Operation::UpsertLlmProvider { .. })
            | Some(Operation::DeleteLlmProvider { .. })
            | Some(Operation::TestLlmProvider { .. })
            | Some(Operation::ExportLlmProviders { .. })
            | Some(Operation::ImportLlmProviders { .. }) => unreachable!(),
            Some(operation) => {
                let id = match &operation {
                    Operation::Reserve { id, .. }
                    | Operation::Patch { id, .. }
                    | Operation::Delete { id } => id.clone(),
                    Operation::List { .. }
                    | Operation::RenameDevice { .. }
                    | Operation::SetDeviceColorScheme { .. }
                    | Operation::SetAcpPolicy { .. }
                    | Operation::ListDir { .. }
                    | Operation::CreateDir { .. }
                    | Operation::RepairAcpAdapter { .. }
                    | Operation::ListAcpSessions { .. }
                    | Operation::AcpHandoffInfo { .. }
                    | Operation::UpgradeOmtc { .. }
                    | Operation::AgentResources { .. }
                    | Operation::ListLlmProvidersDetail
                    | Operation::UpsertLlmProvider { .. }
                    | Operation::DeleteLlmProvider { .. }
                    | Operation::TestLlmProvider { .. }
                    | Operation::ExportLlmProviders { .. }
                    | Operation::ImportLlmProviders { .. } => unreachable!(),
                };
                if let Operation::Patch {
                    id: ref pid,
                    acknowledge_activity: Some(true),
                    ..
                } = operation
                    && let Some(mgr) = self.acp_manager()
                {
                    mgr.acknowledge_activity(pid);
                }
                let acp_rename_target = if let Operation::Patch {
                    id: ref pid,
                    name: Some(ref new_name),
                    ..
                } = operation
                {
                    Some((pid.clone(), new_name.clone()))
                } else {
                    None
                };
                let acp_keep_alive_target = if let Operation::Patch {
                    id: ref pid,
                    keep_alive: Some(ka),
                    ..
                } = operation
                {
                    Some((pid.clone(), ka))
                } else {
                    None
                };
                apply(&mut next, operation, now)?;
                if let Some((pid, new_name)) = acp_rename_target
                    && let Some(mgr) = self.acp_manager()
                {
                    mgr.rename_session(&pid, new_name);
                }
                if let Some((pid, ka)) = acp_keep_alive_target
                    && let Some(mgr) = self.acp_manager()
                {
                    mgr.set_keep_alive(&pid, ka);
                }
                CatalogReturn::Single(id)
            }
            None => CatalogReturn::List {
                after: String::new(),
            },
        };
        let mut excess = next
            .values()
            .filter(|row| !row.imported)
            .count()
            .saturating_sub(ROW_LIMIT);
        if excess > 0 {
            let mut exited: Vec<_> = next
                .values()
                .filter(|row| !row.imported && matches!(row.status, Status::Exited | Status::Lost))
                .map(|row| (row.updated_ms, row.id.clone()))
                .collect();
            exited.sort_unstable();
            for (_, id) in exited {
                next.remove(&id);
                excess -= 1;
                if excess == 0 {
                    break;
                }
            }
        }
        if next != *current {
            self.save(&next)?;
            *current = next;
            self.notify_changed();
        }
        let include_acp_agents = matches!(
            &ret_mode,
            CatalogReturn::List { after } if after.is_empty()
        );
        let visible = |row: &&Session| row.status != Status::Deleted;
        let mut sessions: Vec<_> = match ret_mode {
            CatalogReturn::Empty => Vec::new(),
            CatalogReturn::Single(id) => current
                .get(&id)
                .filter(visible)
                .cloned()
                .into_iter()
                .collect(),
            CatalogReturn::List { after } => current
                .range((std::ops::Bound::Excluded(after), std::ops::Bound::Unbounded))
                .map(|(_, row)| row)
                .filter(visible)
                .take(PAGE_SIZE + 1)
                .cloned()
                .collect(),
        };
        let next = if sessions.len() > PAGE_SIZE {
            sessions.pop();
            sessions.last().map(|row| row.id.clone())
        } else {
            None
        };
        // Release BOTH catalog locks before performing filesystem discovery
        // (`device-name`, ACP agents, LLM providers) on a blocking thread.
        drop(_disk_lock);
        drop(current);
        let acp_mgr_for_stats = self.acp_manager().cloned();
        let include_acp_policy = include_acp_agents || acp_policy_override.is_some();
        let (
            device_name,
            device_color_scheme,
            device_color_scheme_explicit,
            acp_agents,
            llm_providers,
            acp_policy,
            acp_memory_stats,
        ) = tokio::task::spawn_blocking(move || {
            let device_name = device_name_override
                .map(|name| (name, true))
                .unwrap_or_else(|| read_device_name_at(&name_path));
            let (device_color_scheme, device_color_scheme_explicit) = device_color_override
                .unwrap_or_else(|| read_device_color_scheme_state_at(&color_path));
            let acp_agents = if include_acp_agents {
                crate::acp_registry::discover_agents_cached()
                    .into_iter()
                    .map(|a| a.to_public())
                    .collect()
            } else {
                Vec::new()
            };
            let llm_providers = if include_acp_agents {
                crate::llm_proxy::discover_public_providers()
            } else {
                Vec::new()
            };
            let acp_policy = if include_acp_policy {
                Some(
                    acp_policy_override
                        .unwrap_or_else(|| crate::acp_policy::read_acp_policy_at(&policy_path)),
                )
            } else {
                None
            };
            let acp_memory_stats = if include_acp_policy {
                acp_mgr_for_stats.as_ref().map(|mgr| mgr.memory_stats())
            } else {
                None
            };
            (
                device_name,
                device_color_scheme,
                device_color_scheme_explicit,
                acp_agents,
                llm_providers,
                acp_policy,
                acp_memory_stats,
            )
        })
        .await
        .map_err(|e| format!("catalog metadata discovery failed: {e}"))?;
        let (device_name, device_name_explicit) = device_name;
        Ok(CatalogPage {
            sessions,
            next,
            device_name,
            device_name_explicit,
            client_os: std::env::consts::OS.to_string(),
            client_version: omt_common::version::CLIENT_BUILD.to_string(),
            device_color_scheme,
            device_color_scheme_explicit,
            acp_agents,
            llm_providers,
            dir_listing,
            acp_repair: None,
            acp_sessions: None,
            acp_handoff_info: None,
            acp_policy,
            acp_memory_stats,
            upgrade_result: None,
            agent_resources: None,
            llm_providers_detail: None,
            llm_test_result: None,
            llm_providers_export: None,
            llm_import_count: None,
        })
    }

    pub(crate) async fn maintain(&self, stop: &CancellationToken) {
        // CLI and file edits bypass the catalog RPCs. Reuse the public list
        // already discovered on each maintenance pass, without rereading secrets.
        let mut previous_providers = None;
        let mut interval = tokio::time::interval(Duration::from_secs(3));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = stop.cancelled() => return,
                _ = interval.tick() => {}
            }
            let updated = tokio::select! {
                _ = stop.cancelled() => return,
                result = self.request("") => result,
            };
            let page = match updated {
                Ok(page) => page,
                Err(error) => {
                    tracing::debug!(%error, "updating device session catalog");
                    continue;
                }
            };
            if previous_providers.as_ref().is_some_and(|prev| prev != &page.llm_providers) {
                self.notify_changed();
            }
            previous_providers = Some(page.llm_providers);
            let pending: Vec<_> = self
                .state
                .lock()
                .await
                .values()
                .filter(|row| row.kill_pending)
                .map(|row| row.id.clone())
                .take(16)
                .collect();
            for id in pending {
                let result = tokio::select! {
                    _ = stop.cancelled() => return,
                    result = self.purge_session(&id) => result,
                };
                if let Err(error) = result {
                    tracing::debug!(%error, session_id = %id, "applying device session deletion");
                }
            }
        }
    }

    async fn purge_session(&self, id: &str) -> Result<(), String> {
        if let Some(mgr) = self.acp_manager()
            && mgr.purge_session(id).await
        {
            let mut current = self.state.lock().await;
            let _disk_lock = self.lock_disk()?;
            *current = self.read_disk_rows()?;
            let mut next = current.clone();
            if let Some(row) = next.get_mut(id) {
                row.kill_pending = false;
                self.save(&next)?;
                *current = next;
            }
            return Ok(());
        }
        let try_catalog_delete =
            holder_supports_catalog_delete(crate::runtime::recorded_holder_version().as_deref());
        let mut confirmed = false;

        if try_catalog_delete {
            let (ack, mut reply) = tokio::sync::mpsc::channel(1);
            let sid = id.to_string();
            let (writer, reader) = self
                .connect_holder_with_runtime_trust(move |message| {
                    if message.msg_type == "catalog_deleted" && message.session_id == sid {
                        let _ = ack.try_send(());
                    }
                })
                .await?;
            let wait_res = async {
                writer
                    .send(HolderMessage {
                        msg_type: "catalog_delete".into(),
                        session_id: id.to_string(),
                        purge_last_page: true,
                        ..Default::default()
                    })
                    .await?;
                match tokio::time::timeout(Duration::from_secs(2), reply.recv()).await {
                    Ok(Some(())) => Ok(true),
                    Ok(None) => Err("holder closed during session deletion".to_string()),
                    Err(_) => Ok(false), // Older holder silently ignores `catalog_delete`
                }
            }
            .await;
            drop(writer);
            reader.abort();
            confirmed = wait_res?;
        }

        if !confirmed {
            // Compatibility path for pre-1.10.3 holders kept alive across `omtc upgrade`:
            // synchronously write + flush legacy `kill` + `last_page_purge` directly to
            // the holder socket (propagating any write/flush error), then confirm via
            // `list_sessions` that the PTY is no longer live.
            let endpoint = uds_client::HolderEndpoint::read(&self.socket)?;
            let trust = crate::runtime::holder_trust_at(&endpoint);
            let msgs = [
                HolderMessage {
                    msg_type: "kill".into(),
                    session_id: id.to_string(),
                    purge_last_page: true,
                    ..Default::default()
                },
                HolderMessage {
                    msg_type: "last_page_purge".into(),
                    session_id: id.to_string(),
                    ..Default::default()
                },
            ];
            uds_client::send_messages_with_trust(&self.socket, &endpoint, &msgs, &trust).await?;

            let mut still_live = true;
            for attempt in 0..3 {
                if attempt > 0 {
                    tokio::time::sleep(Duration::from_millis(150)).await;
                }
                let (live, _) = self.list_holder_sessions().await?;
                if !live.iter().any(|s| s.id == id && s.running) {
                    still_live = false;
                    break;
                }
            }
            if still_live {
                return Err("legacy holder still reports session running after kill".into());
            }
        }

        let mut current = self.state.lock().await;
        let _disk_lock = self.lock_disk()?;
        *current = self.read_disk_rows()?;
        let mut next = current.clone();
        if let Some(row) = next.get_mut(id) {
            row.kill_pending = false;
            self.save(&next)?;
            *current = next;
        }
        Ok(())
    }
}

fn is_ghost_exited_row(row: &Session) -> bool {
    row.status == Status::Exited
        && row.exit_code == Some(-1)
        && row.name.is_empty()
        && row.cmd.is_empty()
        && row.group_name.is_empty()
        && row.pid == 0
        && !row.named
        && !row.imported
        && row.session_kind.is_none()
}

/// Holders < 1.10.3 do not recognize `catalog_delete` / `catalog_deleted`.
/// Returns `true` when the recorded version is >= 1.10.3 OR absent/unparseable
/// (so we probe the modern path first and fall back on timeout).
fn holder_supports_catalog_delete(recorded: Option<&str>) -> bool {
    let Some(raw) = recorded.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    let mut parts = raw.split('.');
    let Some(major) = parts.next().and_then(|p| p.parse::<u32>().ok()) else {
        return true;
    };
    let Some(minor) = parts.next().and_then(|p| p.parse::<u32>().ok()) else {
        return true;
    };
    let Some(patch) = parts.next().and_then(|p| p.parse::<u32>().ok()) else {
        return true;
    };
    (major, minor, patch) >= (1, 10, 3)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropping_catalog_releases_its_acp_manager() {
        let (changes, _) = tokio::sync::broadcast::channel(16);
        let catalog = Arc::new(Catalog {
            path: PathBuf::from("device-sessions.json"),
            socket: String::new(),
            state: Mutex::new(BTreeMap::new()),
            changes,
            change_seq: std::sync::atomic::AtomicU64::new(0),
            acp_manager: OnceLock::new(),
        });
        let manager = Arc::new(crate::acp::AcpManager::new_deferred(Some(catalog.clone())));
        let weak_manager = Arc::downgrade(&manager);
        let weak_catalog = Arc::downgrade(&catalog);
        catalog.set_acp_manager(manager);
        assert!(weak_manager.upgrade().is_some());
        drop(catalog);
        assert!(weak_catalog.upgrade().is_none());
        assert!(weak_manager.upgrade().is_none());
    }

    #[cfg(windows)]
    #[test]
    fn windows_picker_drive_roots() {
        let list = list_directory_for_picker("~").unwrap();
        assert!(!list.cwd.starts_with(r"\\?\"));
        assert!(list.drives.contains(&list.cwd[..3].to_ascii_uppercase()));
        for disk in list.drives.iter().filter(|d| std::path::Path::new(d).is_dir()) {
            let root = list_directory_for_picker(disk).unwrap();
            assert_eq!(root.cwd, *disk);
            assert_eq!(root.parent, None);
            assert!(root.entries.iter().all(|entry| entry.path.starts_with(disk)));
        }
        assert_eq!(display_directory(std::path::Path::new(r"\\?\UNC\server\share")), r"\\server\share");
    }

    #[test]
    fn device_name_persists_and_falls_back_to_hostname() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("device-name");
        let (hostname, explicit) = read_device_name_at(&path);
        assert!(!hostname.is_empty());
        assert!(!explicit);
        std::fs::write(&path, "    ").unwrap();
        assert_eq!(read_device_name_at(&path), (hostname, false));

        let saved = write_device_name_at(&path, "  Mac Mini M6  ").unwrap();
        assert_eq!(saved, "Mac Mini M6");
        assert_eq!(read_device_name_at(&path), (saved, true));

        assert!(write_device_name_at(&path, "   ").is_err());
        assert!(write_device_name_at(&path, "bad\nname").is_err());
        assert!(write_device_name_at(&path, &"a".repeat(129)).is_err());
    }

    #[test]
    fn rename_device_operation_deserializes() {
        let op: Operation =
            serde_json::from_str(r#"{"op":"rename_device","name":"Studio Box"}"#).unwrap();
        match op {
            Operation::RenameDevice { name } => assert_eq!(name, "Studio Box"),
            _ => panic!("expected RenameDevice"),
        }
    }

    #[test]
    fn holder_catalog_delete_version_gate() {
        assert!(!holder_supports_catalog_delete(Some("1.9.11")));
        assert!(!holder_supports_catalog_delete(Some("1.10.2")));
        assert!(holder_supports_catalog_delete(Some("1.10.3")));
        assert!(holder_supports_catalog_delete(Some("1.11.0")));
        assert!(holder_supports_catalog_delete(Some("2.0.0")));
        assert!(holder_supports_catalog_delete(None));
        assert!(holder_supports_catalog_delete(Some("")));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn purge_session_falls_back_to_legacy_kill_on_pre_1_10_3_holder() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::UnixListener;

        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("legacy-holder.sock");
        let catalog_path = dir.path().join("device-sessions.json");
        let listener = UnixListener::bind(&sock_path).unwrap();
        let killed = Arc::new(AtomicBool::new(false));
        let purged_last_page = Arc::new(AtomicBool::new(false));
        let killed_srv = killed.clone();
        let purged_srv = purged_last_page.clone();

        let server = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let killed_conn = killed_srv.clone();
                let purged_conn = purged_srv.clone();
                tokio::spawn(async move {
                    let (rd, mut wr) = stream.into_split();
                    let mut lines = BufReader::new(rd).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let Ok(msg) = serde_json::from_str::<HolderMessage>(&line) else {
                            continue;
                        };
                        match msg.msg_type.as_str() {
                            "hello" | "catalog_delete" => {
                                // Old holder silently ignores `catalog_delete` (no reply).
                            }
                            "last_page_purge" => {
                                if msg.session_id == "sess-legacy-1" {
                                    purged_conn.store(true, Ordering::SeqCst);
                                }
                            }
                            "kill" => {
                                if msg.session_id == "sess-legacy-1" {
                                    killed_conn.store(true, Ordering::SeqCst);
                                }
                            }
                            "list" => {
                                let sessions = if killed_conn.load(Ordering::SeqCst) {
                                    vec![]
                                } else {
                                    vec![omtc_lib::holder::SessionInfo {
                                        id: "sess-legacy-1".into(),
                                        pid: 42,
                                        cmd: "sh".into(),
                                        running: true,
                                        name: "s1".into(),
                                        cmdline: String::new(),
                                        preview: String::new(),
                                        tty: String::new(),
                                    }]
                                };
                                let reply = HolderMessage {
                                    msg_type: "list_result".into(),
                                    sessions,
                                    ..Default::default()
                                };
                                let mut out = serde_json::to_vec(&reply).unwrap();
                                out.push(b'\n');
                                let _ = wr.write_all(&out).await;
                            }
                            _ => {}
                        }
                    }
                });
            }
        });

        let mut rows = BTreeMap::new();
        rows.insert(
            "sess-legacy-1".to_string(),
            Session {
                id: "sess-legacy-1".into(),
                status: Status::Deleted,
                kill_pending: true,
                ..Session::default()
            },
        );
        let (changes, _) = tokio::sync::broadcast::channel(16);
        let catalog = Catalog {
            path: catalog_path.clone(),
            socket: sock_path.to_string_lossy().into_owned(),
            state: Mutex::new(rows.clone()),
            changes,
            change_seq: std::sync::atomic::AtomicU64::new(0),
            acp_manager: OnceLock::new(),
        };
        catalog.save(&rows).unwrap();

        catalog.purge_session("sess-legacy-1").await.unwrap();
        assert!(killed.load(Ordering::SeqCst));
        assert!(purged_last_page.load(Ordering::SeqCst));
        let state = catalog.state.lock().await;
        assert!(!state.get("sess-legacy-1").unwrap().kill_pending);
        server.abort();
    }

    #[tokio::test]
    async fn handoff_rejects_public_cleartext_http_before_sending_token() {
        let dir = tempfile::tempdir().unwrap();
        let (changes, _) = tokio::sync::broadcast::channel(16);
        let catalog = Catalog {
            path: dir.path().join("device-sessions.json"),
            socket: dir.path().join("unused.sock").to_string_lossy().into_owned(),
            state: Mutex::new(BTreeMap::new()),
            changes,
            change_seq: std::sync::atomic::AtomicU64::new(0),
            acp_manager: OnceLock::new(),
        };
        let cfg = omtc_lib::config::ClientConfig {
            device_id: "dev-plain".into(),
            device_token: "tok-plain".into(),
            server_url_cache: "http://public.example.invalid".into(),
            ..omtc_lib::config::ClientConfig::default()
        };
        let err = catalog.handoff_from_omts(&cfg).await.unwrap_err();
        assert!(err.contains("cleartext HTTP is not allowed"), "unexpected: {err}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn rename_device_with_over_128_sessions_returns_no_next_cursor() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("pty.sock");
        let catalog_path = dir.path().join("device-sessions.json");
        let listener = tokio::net::UnixListener::bind(&sock_path).unwrap();
        let server = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let (rd, mut wr) = stream.into_split();
                    let mut lines = BufReader::new(rd).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let Ok(msg) = serde_json::from_str::<HolderMessage>(&line) else {
                            continue;
                        };
                        if msg.msg_type == "list" {
                            let reply = HolderMessage {
                                msg_type: "list_result".into(),
                                sessions: Vec::new(),
                                ..Default::default()
                            };
                            let mut out = serde_json::to_vec(&reply).unwrap();
                            out.push(b'\n');
                            let _ = wr.write_all(&out).await;
                        }
                    }
                });
            }
        });
        let mut rows = BTreeMap::new();
        for idx in 0..135usize {
            let id = format!("sess-{idx:03}");
            rows.insert(
                id.clone(),
                Session {
                    id,
                    status: Status::Exited,
                    ..Session::default()
                },
            );
        }
        let (changes, _) = tokio::sync::broadcast::channel(16);
        let catalog = Catalog {
            path: catalog_path,
            socket: sock_path.to_string_lossy().into_owned(),
            state: Mutex::new(rows.clone()),
            changes,
            change_seq: std::sync::atomic::AtomicU64::new(0),
            acp_manager: OnceLock::new(),
        };
        let mut change_rx = catalog.subscribe();
        catalog.save(&rows).unwrap();
        let before = catalog.request("").await.unwrap();
        let json = serde_json::to_value(before).unwrap();
        assert_eq!(json["device_name_explicit"], false);
        assert!(!json["device_name"].as_str().unwrap().is_empty());
        let page = catalog
            .request(r#"{"op":"rename_device","name":"Studio Mac"}"#)
            .await
            .unwrap();
        assert_eq!(page.device_name, "Studio Mac");
        assert!(page.device_name_explicit);
        assert!(page.sessions.is_empty());
        assert!(page.next.is_none());
        assert_eq!(change_rx.try_recv().ok(), Some(1));

        assert!(!page.device_color_scheme_explicit);
        // Device and session color scheme persistence + validation
        let color_page = catalog
            .request(r#"{"op":"set_device_color_scheme","color_scheme":{"preset":"claude-light"}}"#)
            .await
            .unwrap();
        assert_eq!(
            color_page.device_color_scheme,
            Some(serde_json::json!({"preset": "claude-light"}))
        );
        assert!(color_page.device_color_scheme_explicit);
        let patched = catalog
            .request(r##"{"op":"patch","id":"sess-000","color_scheme":{"mode":"dark","custom":{"background":"#111111"}}}"##)
            .await
            .unwrap();
        assert_eq!(patched.sessions.len(), 1);
        assert_eq!(
            patched.sessions[0].color_scheme,
            Some(serde_json::json!({"mode": "dark", "custom": {"background": "#111111"}}))
        );
        assert!(patched.sessions[0].color_scheme_explicit);
        let patched_clear = catalog
            .request(r#"{"op":"patch","id":"sess-000","color_scheme":null}"#)
            .await
            .unwrap();
        assert_eq!(patched_clear.sessions.len(), 1);
        assert_eq!(patched_clear.sessions[0].color_scheme, None);
        assert!(patched_clear.sessions[0].color_scheme_explicit);
        assert!(catalog
            .request(r#"{"op":"set_device_color_scheme","color_scheme":{"mode":"invalid"}}"#)
            .await
            .is_err());
        let cleared = catalog
            .request(r#"{"op":"set_device_color_scheme","color_scheme":null}"#)
            .await
            .unwrap();
        assert_eq!(cleared.device_color_scheme, None);
        assert!(cleared.device_color_scheme_explicit);
        assert!(holder_supports_catalog_delete(Some("2.0.0")));

        server.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unknown_recent_exit_does_not_resurrect_ghost_row_and_existing_ghosts_are_pruned() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("pty.sock");
        let catalog_path = dir.path().join("device-sessions.json");
        let listener = tokio::net::UnixListener::bind(&sock_path).unwrap();
        let server = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let (rd, mut wr) = stream.into_split();
                    let mut lines = BufReader::new(rd).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let Ok(msg) = serde_json::from_str::<HolderMessage>(&line) else {
                            continue;
                        };
                        if msg.msg_type == "list" {
                            let reply = HolderMessage {
                                msg_type: "list_result".into(),
                                sessions: Vec::new(),
                                recently_exited: vec![
                                    serde_json::from_value(serde_json::json!({
                                        "id": "deleted-ghost-1",
                                        "exit_code": -1,
                                    }))
                                    .unwrap(),
                                    serde_json::from_value(serde_json::json!({
                                        "id": "known-real-1",
                                        "exit_code": 0,
                                    }))
                                    .unwrap(),
                                ],
                                ..Default::default()
                            };
                            let mut out = serde_json::to_vec(&reply).unwrap();
                            out.push(b'\n');
                            let _ = wr.write_all(&out).await;
                        }
                    }
                });
            }
        });

        let mut rows = BTreeMap::new();
        rows.insert(
            "legacy-ghost-2".into(),
            Session {
                id: "legacy-ghost-2".into(),
                status: Status::Exited,
                exit_code: Some(-1),
                created_ms: 1_700_000_000_000,
                updated_ms: 1_700_000_000_000,
                ..Session::default()
            },
        );
        rows.insert(
            "known-real-1".into(),
            Session {
                id: "known-real-1".into(),
                name: "bash".into(),
                cmd: "bash".into(),
                status: Status::Running,
                named: true,
                ..Session::default()
            },
        );

        let (changes, _) = tokio::sync::broadcast::channel(16);
        let catalog = Catalog {
            path: catalog_path.clone(),
            socket: sock_path.to_string_lossy().into_owned(),
            state: Mutex::new(rows.clone()),
            changes,
            change_seq: std::sync::atomic::AtomicU64::new(0),
            acp_manager: OnceLock::new(),
        };
        catalog.save(&rows).unwrap();

        let page = catalog.request("").await.unwrap();
        let ids: Vec<&str> = page.sessions.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["known-real-1"]);
        assert_eq!(page.sessions[0].status, Status::Exited);
        assert_eq!(page.sessions[0].exit_code, Some(0));

        let on_disk: BTreeMap<String, Session> =
            serde_json::from_slice(&std::fs::read(&catalog_path).unwrap()).unwrap();
        assert!(!on_disk.contains_key("deleted-ghost-1"));
        assert!(!on_disk.contains_key("legacy-ghost-2"));
        assert!(on_disk.contains_key("known-real-1"));

        server.abort();
    }

    #[test]
    fn upgrade_omtc_operation_parses_and_cooldown_guards_concurrent_triggers() {
        let op: Operation = serde_json::from_str(r#"{"op":"upgrade_omtc"}"#).unwrap();
        assert!(matches!(
            op,
            Operation::UpgradeOmtc {
                release_host: None,
                version: None,
            }
        ));
        let op_with_opts: Operation = serde_json::from_str(
            r#"{"op":"upgrade_omtc","release_host":"https://mirror.example.com/dist","version":"5.13.3-beta.1"}"#,
        )
        .unwrap();
        assert!(matches!(
            op_with_opts,
            Operation::UpgradeOmtc {
                release_host: Some(_),
                version: Some(_),
            }
        ));

        let slot = std::sync::Mutex::new(None);
        let t0 = std::time::Instant::now();
        assert!(try_begin_remote_upgrade(&slot, t0, REMOTE_UPGRADE_COOLDOWN));
        assert!(!try_begin_remote_upgrade(
            &slot,
            t0 + Duration::from_secs(5),
            REMOTE_UPGRADE_COOLDOWN
        ));
        assert!(try_begin_remote_upgrade(
            &slot,
            t0 + REMOTE_UPGRADE_COOLDOWN,
            REMOTE_UPGRADE_COOLDOWN
        ));
    }

    #[test]
    fn create_directory_for_picker_validates_name_and_returns_new_listing() {
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().to_string_lossy().into_owned();
        assert!(create_directory_for_picker(&parent, "").is_err());
        assert!(create_directory_for_picker(&parent, "..").is_err());
        assert!(create_directory_for_picker(&parent, "a/b").is_err());

        let listing = create_directory_for_picker(&parent, "my-workspace").unwrap();
        assert!(listing.cwd.ends_with("my-workspace"));
        assert!(tmp.path().join("my-workspace").is_dir());
        assert!(create_directory_for_picker(&parent, "my-workspace").is_err());
    }
}

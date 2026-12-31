use std::collections::{HashMap, HashSet, VecDeque};
use std::future::poll_fn;
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use omtc_lib::ws::TerminalMessage;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWrite, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, Notify, mpsc, oneshot};

#[path = "acp_login.rs"]
mod login;
use crate::acp_registry::{AcpAgentDescriptor, resolve_agent};
mod history_archive;
mod sub_term;

pub(crate) trait SessionIndex: Send + Sync {
    fn acp_store_dir(&self) -> PathBuf;
    fn acp_policy_path(&self) -> PathBuf;
    fn acp_rehydratable_ids(&self) -> Vec<String>;
    fn acp_row_metadata(&self, sid: &str) -> Option<(String, String, String, Option<String>, bool)>;
    fn is_deleted_on_disk(&self, sid: &str) -> bool;
    fn deleted_session_ids(&self) -> HashSet<String>;
    fn notify_changed(&self);
}
use crate::llm_proxy::AgentProxyBinding;

pub(crate) mod npx_repair;

fn agent_command(
    descriptor: &AcpAgentDescriptor,
    extra_env: &HashMap<String, String>,
    cwd: &Path,
    use_proxy: bool,
) -> Result<Command, String> {
    agent_command_with_options(descriptor, extra_env, cwd, use_proxy, true)
}

pub(crate) fn agent_command_with_options(
    descriptor: &AcpAgentDescriptor,
    extra_env: &HashMap<String, String>,
    cwd: &Path,
    use_proxy: bool,
    allow_cached_direct: bool,
) -> Result<Command, String> {
    let direct_launch = if allow_cached_direct {
        npx_repair::cached_direct_launch(descriptor)
    } else {
        None
    };
    let (program, launch_args): (std::ffi::OsString, Vec<String>) = match direct_launch {
        Some((node_bin, args)) => (node_bin.into_os_string(), args),
        None => (descriptor.command.clone().into(), descriptor.args.clone()),
    };
    let mut command = Command::new(&program);
    let spawn_path = crate::acp_registry::effective_agent_path_for_program(
        Path::new(&program),
        &crate::acp_registry::effective_agent_path(),
    );
    command
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env("PATH", spawn_path);
    if is_npx_command(&program.to_string_lossy()) {
        // Complete built-in adapters already launch directly via node. On a
        // cold install or repair, stale npm packuments can disagree on the
        // latest version and cause ETARGET before ACP initialization.
        if npx_repair::target(descriptor).is_some() {
            command
                .env("npm_config_prefer_offline", "false")
                .env("npm_config_prefer_online", "true");
        }
        command
            .env("npm_config_audit", "false")
            .env("npm_config_fund", "false")
            .env("npm_config_update_notifier", "false");
    }
    command.envs(&descriptor.env).envs(extra_env);
    crate::agent_proxy::apply(command.as_std_mut(), &descriptor.id);
    if descriptor.id == "pi"
        && (npx_repair::target(descriptor).is_some()
            || (descriptor.source == "native" && Path::new(&descriptor.command).file_stem()
                .is_some_and(|s| s.eq_ignore_ascii_case(std::ffi::OsStr::new("openma-pi-acp")))))
        && !launch_args.iter().any(|a| a == "--pi-package-dir" || a.starts_with("--pi-package-dir="))
    {
        crate::acp_registry::configure_pi_sdk(command.as_std_mut(), cwd);
    }
    if descriptor.id == "claude" && (descriptor.source == "native" || npx_repair::target(descriptor).is_some()) {
        // Legacy `@zed-industries/claude-code-acp` bundled an older CLI; inject
        // host `claude` only for it. `@agentclientprotocol/claude-agent-acp`
        // bundles its own newer native CLI and fails startup if forced onto an
        // older host `claude` (< minimumClaudeCodeVersion).
        let is_legacy_claude_code_acp = descriptor.is_legacy_adapter();
        let executable = "CLAUDE_CODE_EXECUTABLE";
        if is_legacy_claude_code_acp
            && !use_proxy
            && !extra_env.contains_key(executable)
            && !descriptor.env.contains_key(executable)
            && std::env::var_os(executable).is_none()
            && let Some(path) = crate::acp_registry::find_executable("claude")
            && path.is_absolute()
            && (!cfg!(windows) || path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("exe")))
        {
            command.env(executable, path);
        }
        let preload = BASE64.encode(include_bytes!("acp/claude_turns.mjs"));
        let mut options = extra_env.get("NODE_OPTIONS").or_else(|| descriptor.env.get("NODE_OPTIONS"))
            .map(std::ffi::OsString::from).or_else(|| std::env::var_os("NODE_OPTIONS")).unwrap_or_default();
        options.push(format!(" --import=data:text/javascript;base64,{preload}"));
        command.env("NODE_OPTIONS", options);
    }
    #[cfg(unix)]
    command.process_group(0);
    if use_proxy && descriptor.id.eq_ignore_ascii_case("pi") {
        crate::llm_proxy::configure_pi_proxy_args(command.as_std_mut(), &launch_args)?;
    } else {
        command.args(&launch_args);
    }
    Ok(command)
}

pub(crate) const ACP_CREATE_CMD: &str = "__omt_acp__";
const ACP_SESSION_NOT_FOUND: &str = "ACP 'session/load' error: Session not found (no transcript found by the agent)";

const MAX_HISTORY_EVENTS: usize = 2000;
const MAX_HISTORY_PAGE_EVENTS: usize = 96;
const MAX_HISTORY_PAGE_BYTES: usize = 192 * 1024;
const MAX_HISTORY_DETAILS: usize = 32;
const MAX_HISTORY_BYTES: usize = 8 * 1024 * 1024;
const MAX_PERSISTED_HISTORY_EVENTS: usize = 500;
const MAX_PERSISTED_HISTORY_BYTES: usize = 2 * 1024 * 1024;
const MAX_QUEUED_PROMPTS: usize = 16;
const MAX_ATTACHMENTS_PER_PROMPT: usize = 8;
const MAX_IMAGE_ATTACHMENT_B64_BYTES: usize = 12 * 1024 * 1024;
const MAX_WIRE_EVENT_BYTES: usize = 480 * 1024;
const MAX_TEXT_FIELD_BYTES: usize = 128 * 1024;
const MAX_LOCATIONS: usize = 64;
const MAX_CONTENT_ITEMS: usize = 16;
const MAX_FS_FILE_BYTES: usize = 4 * 1024 * 1024;
const INIT_TIMEOUT: Duration = Duration::from_secs(45);
const NPX_INIT_TIMEOUT: Duration = Duration::from_secs(120);

fn is_npx_command(command: &str) -> bool {
    let base = Path::new(command)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(command)
        .to_ascii_lowercase();
    matches!(base.as_str(), "npx" | "npx.cmd" | "npx.exe" | "bunx" | "bunx.exe")
}

fn configured_init_timeout() -> Option<Duration> {
    if let Ok(raw) = std::env::var("OMT_ACP_INIT_TIMEOUT_SECS")
        && let Ok(secs) = raw.trim().parse::<u64>()
        && secs > 0
    {
        return Some(Duration::from_secs(secs));
    }
    None
}

// OpenCode can wait 60s for a remote MCP before continuing without it.
// Keep waiting on the original RPC: retrying session/new can create duplicates.
fn session_open_timeout(agent: &str, init: Duration, configured: Option<Duration>) -> Duration {
    if agent.eq_ignore_ascii_case("opencode") {
        configured.unwrap_or_else(|| init.max(Duration::from_secs(120)))
    } else {
        init
    }
}

fn init_timeout_for_command(command: &str) -> Duration {
    if let Some(timeout) = configured_init_timeout() {
        return timeout;
    }
    if is_npx_command(command) {
        NPX_INIT_TIMEOUT
    } else {
        INIT_TIMEOUT
    }
}
const RPC_TIMEOUT: Duration = Duration::from_secs(30);
const PROMPT_PERMISSION_UNCONFIRMED: &str = "Agent permission mode could not be confirmed before sending";
const STDIN_WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const SUBSCRIBER_QUEUE_CAP: usize = 1024;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum AcpPermissionMode {
    #[default]
    Ask = 0,
    AutoEdit = 1,
    Yolo = 2,
}

impl AcpPermissionMode {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::AutoEdit => "auto_edit",
            Self::Yolo => "yolo",
        }
    }

    pub(crate) fn rank(self) -> u8 {
        match self {
            Self::Ask => 0,
            Self::AutoEdit => 1,
            Self::Yolo => 2,
        }
    }

    pub(crate) fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ask" | "default" => Some(Self::Ask),
            "auto_edit" | "auto-edit" | "autoedit" | "workspace" => Some(Self::AutoEdit),
            "yolo" | "full_auto" | "full-auto" => Some(Self::Yolo),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct AcpCreateArgs {
    #[serde(default = "default_v1")]
    pub v: u32,
    pub agent_id: String,
    #[serde(default)]
    pub initial_prompt: String,
    #[serde(default)]
    pub history_page_size: usize,
    #[serde(default)]
    pub yolo: bool,
    #[serde(default)]
    pub permission_mode: Option<String>,
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub model_id: Option<String>,
    #[serde(default)]
    pub resume_session_id: Option<String>,
    #[serde(default)]
    pub fork_session: bool,
    #[serde(default)]
    pub user_set_name: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct AcpHistoricalSessionInfo {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cwd: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct AcpSessionListPage {
    pub agent_id: String,
    pub sessions: Vec<AcpHistoricalSessionInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    #[serde(default)]
    pub supports_list: bool,
    #[serde(default)]
    pub supports_load: bool,
    #[serde(default)]
    pub supports_fork: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct AcpHandoffInfo {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub agent_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub agent_name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_session_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub omt_history_file: Option<String>,
}

fn default_goal_status() -> String {
    "active".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct AcpGoalState {
    objective: String,
    #[serde(default = "default_goal_status")]
    status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<String>,
    #[serde(default)]
    updated_at_ms: u64,
}

impl AcpCreateArgs {
    pub(crate) fn effective_permission_mode(&self) -> AcpPermissionMode {
        if let Some(raw) = self.permission_mode.as_deref()
            && let Some(parsed) = AcpPermissionMode::parse(raw)
        {
            return parsed;
        }
        if self.yolo {
            AcpPermissionMode::Yolo
        } else {
            AcpPermissionMode::Ask
        }
    }

    pub(crate) fn resume_target(&self) -> Option<(String, bool)> {
        self.resume_session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|sid| (sid.to_string(), self.fork_session))
    }
}

fn default_v1() -> u32 {
    1
}

#[derive(Debug, Clone)]
pub(crate) struct AcpCatalogSnapshot {
    pub id: String,
    pub name: String,
    pub agent_id: String,
    pub agent_name: String,
    pub cwd: String,
    pub pid: u32,
    pub running: bool,
    pub exit_code: Option<i32>,
    pub agent_state: String,
    pub acp_session_id: Option<String>,
    pub activity_completed_unread: bool,
    pub keep_alive: bool,
    pub synced_name_rev: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct AcpWireEvent {
    pub v: u32,
    pub seq: u64,
    pub ts: u64,
    pub event: Value,
}

impl AcpWireEvent {
    fn new(seq: u64, event: Value) -> Self {
        Self {
            v: 1,
            seq,
            ts: now_ms(),
            event,
        }
    }

    fn snapshot(event: Value) -> Arc<Self> {
        Arc::new(Self::new(0, event))
    }

    pub(crate) fn encode(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_default()
    }

    pub(crate) fn has_detail(&self) -> bool {
        self.event["detail_expired"] != true
            && matches!(
                self.event["type"].as_str(),
                Some("tool_call" | "tool_call_update" | "agent_thought_chunk")
            )
    }

    pub(crate) fn history_summary(self: &Arc<Self>, bytes: usize) -> (Arc<Self>, usize) {
        if self.event.get("type").and_then(Value::as_str) == Some("available_commands") {
            let event = Arc::new(Self {
                v: self.v,
                seq: self.seq,
                ts: self.ts,
                event: json!({
                    "type": "available_commands",
                    "commands_omitted": true,
                }),
            });
            let len = event.encode().len();
            return (event, len);
        }
        if !self.has_detail() {
            return (self.clone(), bytes);
        }
        let src = &self.event;
        let mut summary = json!({"detail_deferred": true});
        for key in [
            "type",
            "turn_id",
            "tool_call_id",
            "title",
            "kind",
            "status",
            "timestamp_unknown",
        ] {
            if let Some(value) = src.get(key) {
                summary[key] = value.clone();
            }
        }
        // 提问的标题和选项可能在同一工具的不同更新里。
        let input = &src["raw_input"];
        if let Some(text) = input["toolSummary"].as_str().or_else(|| input["description"].as_str()) {
            summary["tool_summary"] = truncate_str(text, 256).into();
        }
        if input["questions"].is_array()
            || (input["question"].is_string() && input["options"].is_array())
        {
            summary["interactive"] = true.into();
            summary["raw_input"] = input.clone();
        }
        let event = Arc::new(Self {
            v: self.v,
            seq: self.seq,
            ts: self.ts,
            event: summary,
        });
        let len = event.encode().len();
        (event, len)
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct AcpPromptAttachment {
    pub kind: String, // "image" | "file"
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_b64: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct QueuedPrompt {
    queue_id: String,
    text: String,
    #[serde(default)]
    attachments: Vec<AcpPromptAttachment>,
    #[serde(default)]
    created_at_ms: u64,
    #[serde(default)]
    provider_id: Option<String>,
    #[serde(default)]
    provider_bound: bool,
    #[serde(default)]
    client_req_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    merged_client_req_ids: Vec<String>,
    #[serde(default)]
    delivery_unknown: bool,
    #[serde(default)]
    continuation: bool,
    #[serde(default)]
    auto_retry_attempt: u32,
    #[serde(default)]
    goal_rev: Option<u64>,
}

#[derive(Debug)]
struct SteerTarget {
    child_gen: u64,
    turn_id: String,
    queue_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct QueuedDispatch {
    prompt: QueuedPrompt,
    turn_id: String,
}

impl QueuedDispatch {
    fn uncertain_message(&self) -> String {
        format!(
            "Could not confirm delivery of this queued prompt:\n{}",
            truncate_str(&self.prompt.text, MAX_TEXT_FIELD_BYTES),
        )
    }

    fn uncertain_event(&self) -> Value {
        json!({
            "type": "turn_error",
            "turn_id": self.turn_id,
            "client_req_id": self.prompt.client_req_id,
            "message": self.uncertain_message(),
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PreviousConversation {
    session_id: String,
    cwd: String,
}

const MAX_FORK_CHAIN_DEPTH: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ForkParent {
    session_id: String,
    cutoff_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    acp_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session_name: Option<String>,
}

struct ForkAncestorSegment {
    cutoff_seq: u64,
    archive: crate::acp::history_archive::AcpHistoryArchive,
}

impl ForkAncestorSegment {
    fn is_available(&self) -> bool {
        self.archive.path_exists()
            && self.archive.floor().is_some_and(|f| f > 0 && f <= self.cutoff_seq)
            && self.archive.last_seq().is_some_and(|l| l >= self.cutoff_seq)
    }

    fn floor(&self) -> Option<u64> {
        self.is_available().then(|| self.archive.floor()).flatten()
    }
}

fn fork_ancestors_floor(own_floor: u64, ancestors: &[ForkAncestorSegment]) -> u64 {
    let mut floor = own_floor;
    if floor <= 1 || ancestors.is_empty() {
        return floor;
    }
    for seg in ancestors {
        if floor != seg.cutoff_seq.saturating_add(1) {
            break;
        }
        let Some(seg_floor) = seg.floor() else {
            break;
        };
        floor = seg_floor;
        if floor <= 1 {
            break;
        }
    }
    floor
}

fn resolve_fork_ancestors(store_dir: &Path, root: &ForkParent) -> Vec<ForkAncestorSegment> {
    let mut out = Vec::new();
    let mut visited = HashSet::new();
    let mut next_parent = Some(root.clone());
    while let Some(parent) = next_parent.take() {
        if out.len() >= MAX_FORK_CHAIN_DEPTH
            || parent.cutoff_seq == 0
            || parent.session_id.trim().is_empty()
            || !visited.insert(parent.session_id.clone())
        {
            break;
        }
        let archive = crate::acp::history_archive::AcpHistoryArchive::open_read_only_up_to(
            crate::acp::history_archive::persisted_history_archive_path(
                store_dir,
                &parent.session_id,
            ),
            parent.cutoff_seq,
        );
        let seg = ForkAncestorSegment {
            cutoff_seq: parent.cutoff_seq,
            archive,
        };
        let Some(seg_floor) = seg.floor() else {
            break;
        };
        out.push(seg);
        if seg_floor <= 1 {
            break;
        }
        let Ok(raw) = std::fs::read(persisted_session_path(store_dir, &parent.session_id)) else {
            break;
        };
        let Ok(rec) = serde_json::from_slice::<PersistedAcpSession>(&raw) else {
            break;
        };
        if let Some(gp) = rec.fork_parent
            && seg_floor == gp.cutoff_seq.saturating_add(1)
        {
            next_parent = Some(gp);
        }
    }
    out
}

fn find_fork_parent_on_disk(
    store_dir: &Path,
    exclude_sid: &str,
    agent_id: &str,
    target_acp_sid: &str,
) -> Option<(ForkParent, Vec<ForkAncestorSegment>)> {
    let entries = std::fs::read_dir(store_dir).ok()?;
    let mut best: Option<ForkParent> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(raw) = std::fs::read(&path) else {
            continue;
        };
        let Ok(rec) = serde_json::from_slice::<PersistedAcpSession>(&raw) else {
            continue;
        };
        if rec.id.is_empty()
            || rec.id == exclude_sid
            || !rec.agent_id.eq_ignore_ascii_case(agent_id)
            || rec.acp_session_id.as_deref() != Some(target_acp_sid)
        {
            continue;
        }
        let archive = crate::acp::history_archive::AcpHistoryArchive::open_read_only_up_to(
            crate::acp::history_archive::persisted_history_archive_path(store_dir, &rec.id),
            u64::MAX,
        );
        let Some(cutoff_seq) = archive.last_seq().filter(|&s| s > 0) else {
            continue;
        };
        if best.as_ref().is_some_and(|b| b.cutoff_seq >= cutoff_seq) {
            continue;
        }
        let name = rec.name.trim();
        best = Some(ForkParent {
            session_id: rec.id,
            cutoff_seq,
            acp_session_id: Some(target_acp_sid.to_string()),
            session_name: (!name.is_empty()).then(|| name.to_string()),
        });
    }
    let parent = best?;
    let ancestors = resolve_fork_ancestors(store_dir, &parent);
    if ancestors.is_empty() {
        return None;
    }
    Some((parent, ancestors))
}

fn fork_boundary_notice_event(parent: Option<&ForkParent>) -> Value {
    match parent {
        Some(fp) => {
            let clean_name = fp
                .session_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let text = match clean_name {
                Some(name) => format!("Branched from \"{name}\"."),
                None => "Branched from previous session.".to_string(),
            };
            let mut ev = json!({
                "type": "system_notice",
                "kind": "session_forked",
                "parent_session_id": fp.session_id,
                "cutoff_seq": fp.cutoff_seq,
                "text": text,
            });
            if let Some(name) = clean_name {
                ev["parent_name"] = json!(name);
            }
            ev
        }
        None => json!({
            "type": "system_notice",
            "kind": "session_forked",
            "text": "Branched from previous session.",
        }),
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct PersistedAcpSession {
    #[serde(default = "default_v1")]
    v: u32,
    id: String,
    name: String,
    agent_id: String,
    agent_name: String,
    cwd: String,
    #[serde(default)]
    provider_id: Option<String>,
    #[serde(default)]
    extra_env: HashMap<String, String>,
    #[serde(default)]
    permission_mode: String,
    #[serde(default)]
    mode_sync_pending: bool,
    #[serde(default)]
    mode_downgrade_blocked: bool,
    #[serde(default)]
    pending_downgrade_mode: Option<String>,
    #[serde(default)]
    acp_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous_conversation: Option<PreviousConversation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fork_parent: Option<ForkParent>,
    #[serde(default, rename = "claude_unprompted")]
    unprompted_local: bool,
    #[serde(default)]
    supports_load_session: bool,
    #[serde(default)]
    supports_list_sessions: bool,
    #[serde(default)]
    supports_fork_session: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    active_goal: Option<AcpGoalState>,
    #[serde(default)]
    goal_rev: u64,
    #[serde(default)]
    keep_alive: bool,
    #[serde(default)]
    auto_retry_limit: Option<i32>,
    #[serde(default)]
    omt_name_pinned: bool,
    #[serde(default)]
    explicitly_killed: bool,
    #[serde(default)]
    ready_event: Option<Value>,
    #[serde(default)]
    latest_mode: Option<String>,
    #[serde(default)]
    native_modes_seen: bool,
    #[serde(default)]
    latest_config_options: Option<Value>,
    #[serde(default)]
    latest_commands: Option<Value>,
    #[serde(default)]
    latest_plan: Option<Value>,
    #[serde(default)]
    latest_usage: Option<Value>,
    #[serde(default)]
    latest_models: Option<Value>,
    #[serde(default)]
    selected_model_id: Option<String>,
    #[serde(default)]
    pending_model_id: Option<String>,
    #[serde(default)]
    history_epoch: String,
    #[serde(default)]
    prompt_capabilities: Option<Value>,
    #[serde(default)]
    queued_prompts: Vec<QueuedPrompt>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    unknown_prompts: Vec<QueuedPrompt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dispatching_prompt: Option<QueuedDispatch>,
    #[serde(default)]
    next_seq: u64,
    #[serde(default)]
    next_turn_id: u64,
    #[serde(default)]
    next_perm_id: u64,
    #[serde(default)]
    next_queue_id: u64,
    #[serde(default)]
    history: Vec<AcpWireEvent>,
}

impl PersistedAcpSession {
    fn journal_prompt(&mut self, prompt: &QueuedPrompt, turn_id: &str) {
        self.queued_prompts.retain(|entry| entry.queue_id != prompt.queue_id);
        self.unprompted_local = false;
        self.dispatching_prompt = Some(QueuedDispatch { prompt: prompt.clone(), turn_id: turn_id.to_owned() });
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum ViewerCommand {
    AgentLogin {
        #[serde(default)]
        resume_key: String,
        action: String,
        #[serde(default)]
        reply: String,
    },
    Prompt {
        text: String,
        #[serde(default)]
        attachments: Vec<AcpPromptAttachment>,
        #[serde(default)]
        delivery: Option<String>,
        #[serde(default)]
        client_req_id: Option<String>,
    },
    Cancel,
    CancelQueued {
        queue_id: String,
    },
    InterruptQueued {
        queue_id: String,
        turn_id: String,
        child_gen: u64,
    },
    SendQueuedNow {
        queue_id: String,
    },
    ResendQueued {
        queue_id: String,
    },
    Permission {
        request_id: String,
        #[serde(default)]
        option_id: Option<String>,
        #[serde(default)]
        cancelled: bool,
    },
    SetMode {
        mode_id: String,
    },
    SetModel {
        model_id: String,
    },
    SetProvider {
        #[serde(default)]
        provider_id: Option<String>,
    },
    SetConfig {
        config_id: String,
        value: Value,
    },
    SetPermissionMode {
        mode: String,
    },
    RestartAndContinue {
        mode: String,
        #[serde(default)]
        continue_prompt: Option<String>,
    },
    RestartAdapter,
    Sync {
        #[serde(default)]
        after_seq: u64,
        #[serde(default)]
        history_epoch: Option<String>,
        #[serde(default)]
        history_page_size: usize,
        #[serde(default)]
        resume_history: bool,
        #[serde(default)]
        sync_request_id: Option<String>,
    },
    HistoryPage {
        history_epoch: String,
        request_id: String,
        before_seq: u64,
        limit: usize,
    },
    HistoryDetail {
        history_epoch: String,
        request_id: String,
        seqs: Vec<u64>,
    },
    ListSubagents { session_id: String, child_id: Option<String>, request_id: String },
    StopBackgroundTask { session_id: String, task_id: String },
    SideQuestion { request_id: String, session_id: String, question: String },
    ListSessions {
        #[serde(default)]
        cwd: Option<String>,
        #[serde(default)]
        cursor: Option<String>,
    },
    NewSession,
    LoadSession {
        session_id: String,
        #[serde(default)]
        cwd: Option<String>,
        #[serde(default)]
        fork: bool,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        silent: bool,
    },
    SetCwd {
        cwd: String,
    },
    SetGoal {
        #[serde(default)]
        goal: String,
        #[serde(default)]
        action: Option<String>,
    },
    RenameSession {
        name: String,
    },
    SetKeepAlive {
        keep_alive: bool,
    },
    SetAutoRetryLimit {
        #[serde(default)]
        limit: Option<i32>,
    },
    RetryNow,
    PromoteAllQueued,
    EditLastMessage {
        text: String,
        #[serde(default)]
        attachments: Vec<AcpPromptAttachment>,
        #[serde(default)]
        client_req_id: Option<String>,
        #[serde(default)]
        confirm_fork: bool,
    },
    RefreshQuota {
        #[serde(default)]
        force: bool,
    },
    ConsumeBankedReset {
        #[serde(default)]
        reset_id: Option<String>,
    },
    SubTermOpen {
        #[serde(default)]
        cols: u16,
        #[serde(default)]
        rows: u16,
        #[serde(default)]
        cwd: Option<String>,
        #[serde(default)]
        restart: bool,
        #[serde(default)]
        sender_id: String,
    },
    SubTermInput {
        #[serde(default)]
        data: String,
        #[serde(default)]
        data_b64: String,
    },
    SubTermResize {
        cols: u16,
        rows: u16,
        #[serde(default)]
        sender_id: String,
    },
    SubTermClose {
        #[serde(default)]
        force: bool,
    },
}

enum HistoryRead {
    Page { before_seq: u64, limit: usize },
    Detail { seqs: Vec<u64> },
}

struct PendingPermission {
    valid_option_ids: Vec<(String, String)>, // (option_id, name)
    allow_once_option: Option<(String, String)>,
    tool_kind: String,
    raw_tool_call: Value,
    event: Value,
    is_background: bool,
    tx: oneshot::Sender<PermissionDecision>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::acp) enum PermissionScope {
    Foreground(String),
    Background(String),
}

impl PermissionScope {
    pub(in crate::acp) fn turn_id(&self) -> &str {
        match self {
            Self::Foreground(id) | Self::Background(id) => id.as_str(),
        }
    }

    pub(in crate::acp) fn is_background(&self) -> bool {
        matches!(self, Self::Background(_))
    }
}

enum PermissionDecision {
    Selected {
        option_id: String,
        option_name: String,
        auto_mode_rev: Option<(AcpPermissionMode, u64)>,
    },
    Cancelled,
}

struct SubscriberEntry {
    writer: Arc<Mutex<()>>,
    viewer_tx: mpsc::Sender<TerminalMessage>,
    sub_tx: mpsc::Sender<Arc<Vec<u8>>>,
    history_tx: Option<mpsc::Sender<Arc<Vec<u8>>>>,
    history_page_size: usize,
    resync_needed: Arc<std::sync::atomic::AtomicBool>,
    abort_handle: tokio::task::AbortHandle,
}

#[derive(Serialize)]
struct RestoredHistory {
    epoch: String,
    first: u64,
    through: u64,
}

struct PendingText {
    kind: &'static str,
    turn_id: String,
    text: String,
    deadline: tokio::time::Instant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::acp) enum ForkEditPoint {
    FreshSession,
    AtMessage(String),
}

#[derive(Default)]
struct SessionState {
    pending_text: Option<PendingText>,
    cwd: String,
    next_seq: u64,
    history_epoch: String,
    restored_history: Option<RestoredHistory>,
    history: VecDeque<(Arc<AcpWireEvent>, usize)>,
    history_bytes: usize,
    history_archive: Option<crate::acp::history_archive::AcpHistoryArchive>,
    fork_parent: Option<ForkParent>,
    fork_ancestors: Vec<ForkAncestorSegment>,
    ready_event: Option<Value>,
    latest_plan: Option<Value>,
    latest_mode: Option<String>,
    native_modes_seen: bool,
    latest_config_options: Option<Value>,
    latest_commands: Option<Value>,
    latest_usage: Option<Value>,
    latest_subscription_quota: Option<Value>,
    latest_models: Option<Value>,
    latest_startup_step: Option<Value>,
    last_stderr_category: Option<&'static str>,
    selected_model_id: Option<String>,
    requested_model_id: Option<String>,
    pending_model_id: Option<String>,
    startup_model_target: Option<String>,
    provider_id: Option<String>,
    provider_switching: bool,
    provider_gen: u64,
    last_usage_turn_id: Option<String>,
    prompt_capabilities: Option<Value>,
    queued_prompts: VecDeque<QueuedPrompt>,
    prompt_dispatch: Option<PromptDispatch>,
    // Closing admission and waiting for all accepted prompts are one turn's responsibility.
    steer_waiters: Option<Vec<oneshot::Receiver<()>>>,
    prioritized: Option<String>,
    subscribers: Vec<SubscriberEntry>,
    pending_permissions: HashMap<String, PendingPermission>,
    permission_mode: AcpPermissionMode,
    perm_mode_rev: u64,
    mode_sync_pending: bool,
    mode_downgrade_blocked: bool,
    pending_downgrade_mode: Option<AcpPermissionMode>,
    agent_state: String,
    running: bool,
    explicit_kill: bool,
    deleted: bool,
    exit_code: Option<i32>,
    turn_active: bool,
    codex_thread_active: bool,
    autonomous_turn_active: bool,
    turn_cancelled: bool,
    active_turn_id: Option<String>,
    acp_session_id: Option<String>,
    previous_conversation: Option<PreviousConversation>,
    // Claude and Qoder allocate an ID before the first prompt creates a loadable transcript.
    // Only a locally created, known-empty session may be recreated on wake.
    unprompted_local: bool,
    activity_completed_unread: bool,
    pid: u32,
    sleeping: bool,
    resuming: bool,
    exit_emitted: bool,
    active_lease: Option<(Arc<crate::llm_proxy::LlmProxy>, String)>,
    active_proxy_env: Option<HashMap<String, String>>,
    supports_load_session: bool,
    supports_list_sessions: bool,
    supports_fork_session: bool,
    supports_quota_status: bool,
    supports_native_subagents: bool,
    legacy_adapter: Option<Value>,
    active_goal: Option<AcpGoalState>,
    goal_rev: u64,
    active_turn_goal_rev: u64,
    last_agent_synced_name: Option<String>,
    pending_agent_rename: Option<String>,
    pending_claude_custom_title: Option<String>,
    synced_session_name: Option<String>,
    synced_session_name_rev: u64,
    omt_name_pinned: bool,
    keep_alive: bool,
    auto_retry_limit: Option<i32>,
    last_rewind_cursor_id: Option<String>,
    fork_edit_user_turns: u64,
    fork_edit_prev_point: Option<ForkEditPoint>,
    fork_edit_last_completed_msg_id: Option<String>,
    fork_edit_current_turn_msg_id: Option<String>,
    replay_fork_user_turns: u64,
    replay_fork_prev_point: Option<ForkEditPoint>,
    replay_fork_last_msg_id: Option<String>,
    suppress_replay_updates: bool,
    replaying_history: bool,
    replay_buffer: Option<VecDeque<(Value, usize)>>,
    replay_buffer_bytes: usize,
    replay_user_buf: String,
    replay_user_ts_ms: Option<u64>,
    replay_turn_seq: u64,
    replay_active_turn_id: String,
    resuming_commands: Option<Value>,
    resuming_config_options: Option<Value>,
    child_settings: ChildSettings,
    idle_reaper_started: bool,
    child_gen: u64,
    last_activity_ms: u64,
    background_tasks_gen: u64,
    background_tasks: HashSet<String>,
    active_background_turn_id: Option<String>,
    claude_tasks: VecDeque<Value>,
    subagents: VecDeque<Value>,
    running_tool_ids: HashSet<String>,
    auto_retry_token: u64,
    auto_retry_pending: bool,
    auto_retry_status: Option<Value>,
}

struct ViewerReplayRequest<'a> {
    after_seq: u64,
    client_history_epoch: Option<&'a str>,
    history_page_size: usize,
    resume_history: bool,
    sync_request_id: Option<&'a str>,
}

struct ViewerReplay {
    replay: Vec<Arc<AcpWireEvent>>,
    settle: Vec<Arc<AcpWireEvent>>,
    end: Arc<AcpWireEvent>,
    latest_seq: u64,
    resume: Option<(String, u64)>,
}

#[derive(Clone, Copy)]
struct SessionIdentity<'a> {
    id: &'a str,
    name: &'a str,
    agent_id: &'a str,
    agent_name: &'a str,
    extra_env: &'a HashMap<String, String>,
}

#[derive(Clone)]
struct PromptDispatch {
    steering: bool,
    queue_id: String,
    turn_id: String,
    journaled: bool,
}

struct ClaimedPrompt {
    acp_sid: String,
    turn_id: String,
    child_gen: u64,
    provider_gen: u64,
    prompt_capabilities: Option<Value>,
}

struct PersistedIds {
    next_turn_id: u64,
    next_perm_id: u64,
    next_queue_id: u64,
}

enum ModelTarget {
    Rejected(String),
    UpdatedSleeping,
    ApplyLive(u64),
}

struct ExternalSessionOpenSpec<'a> {
    target_sid: String,
    cwd: &'a str,
    do_fork: bool,
    supports_load: bool,
    supports_fork: bool,
    expected_gen: u64,
    timeout: Duration,
    buffered_replay: bool,
    claude_meta: Option<Value>,
    emit_startup_steps: bool,
    skip_post_fork_replay: bool,
}

fn merge_open_reply_meta(target: &mut Value, source: &Value) {
    let (Some(dst), Some(src)) = (target.as_object_mut(), source.as_object()) else {
        return;
    };
    for key in [
        "models",
        "modes",
        "configOptions",
        "config_options",
    ] {
        let missing_or_null = dst.get(key).is_none_or(Value::is_null);
        if missing_or_null && let Some(val) = src.get(key).filter(|v| !v.is_null()) {
            dst.insert(key.to_string(), val.clone());
        }
    }
}

struct LoadedSessionCommit {
    resolved_sid: String,
    target_cwd: String,
    ready_override: Option<Value>,
    meta: Value,
    replayed_events: Vec<Value>,
    was_fork: bool,
    preserve_history: bool,
    fork_parent: Option<(ForkParent, Vec<ForkAncestorSegment>)>,
    silent: bool,
    new_epoch: String,
    synced_name: Option<String>,
}

struct RespawnCaps {
    new_lease: Option<(Arc<crate::llm_proxy::LlmProxy>, String)>,
    new_proxy_env: Option<HashMap<String, String>>,
    supports_load: bool,
    supports_list: bool,
    supports_fork: bool,
    prompt_caps: Option<Value>,
    current_mode: String,
    config_options: Value,
    models_obj: Option<Value>,
}

type QueueMutationResult<R> = Result<Option<(R, Option<(QueuedPrompt, ClaimedPrompt)>)>, String>;

struct AgentReady<'a> {
    acp_session_id: &'a str,
    supports_load_session: bool,
    supports_list_sessions: bool,
    supports_fork_session: bool,
    prompt_capabilities: Option<Value>,
    event: Value,
}

type NativeMode = (Option<String>, String);

#[derive(Default)]
enum NativePermission {
    #[default]
    Unreported,
    Unknown,
    Current(String),
}

#[derive(Default)]
struct ChildSettings {
    permission: NativePermission,
    work_mode: Option<String>,
    model: Option<String>,
    mode_read_rev: u64,
    model_read_rev: u64,
    pending_write: Option<(u64, SettingField, u64)>,
}

impl ChildSettings {
    fn permission_id(&self) -> Option<&str> {
        match &self.permission {
            NativePermission::Current(mode) => Some(mode),
            _ => None,
        }
    }

    fn mode_id(&self) -> Option<&str> {
        self.permission_id().or(self.work_mode.as_deref())
    }
}

struct ModeRestorePlan {
    revision: u64,
    target: AcpPermissionMode,
    loading_existing_session: bool,
    legacy_modes: Vec<Value>,
    native: Option<NativeMode>,
}

struct PermissionModeChange {
    prev_mode: AcpPermissionMode,
    is_downgrade: bool,
    mode_rev: u64,
    auto_decisions: Vec<(oneshot::Sender<PermissionDecision>, PermissionDecision)>,
    agent_mode_sync: Option<(String, u64, Option<NativeMode>, bool)>,
    immediate_restart_reason: Option<String>,
}

mod state;

fn idle_sleep_duration() -> Option<Duration> {
    let policy = AcpPolicy::default();
    let secs = match std::env::var("OMT_ACP_IDLE_SLEEP_SECS") {
        Ok(raw) => raw.trim().parse::<u64>().unwrap_or(policy.idle_sleep_secs),
        Err(_) => policy.idle_sleep_secs,
    };
    if secs == 0 {
        None
    } else {
        Some(Duration::from_secs(secs))
    }
}

use crate::acp_policy::{
    AcpMemoryStats, AcpPolicy, EvictionCandidate, compute_memory_stats, eviction_idle_ms,
    plan_evictions, read_acp_policy_at, sample_process_tree_rss_bytes, system_total_memory_bytes,
    write_acp_policy_at,
};

type PendingRpcMap = HashMap<u64, PendingRpc>;

struct PendingRpc {
    child_gen: u64,
    settings: SettingsReply,
    response: oneshot::Sender<Result<Value, Value>>,
}

#[derive(Clone, Copy)]
enum SettingField {
    Permission,
    Model,
}

impl SettingField {
    fn revision(self, settings: &ChildSettings) -> u64 {
        match self {
            Self::Permission => settings.mode_read_rev,
            Self::Model => settings.model_read_rev,
        }
    }
}

enum SettingsReply {
    Other,
    Open,
    SetConfig {
        id: String,
        value: Option<String>,
    },
    SetMode {
        mode: String,
        sent_at: Option<(u64, u64)>,
    },
    SetModel {
        model: String,
        sent_at: Option<u64>,
    },
}

impl SettingsReply {
    fn field(&self, options: Option<&Value>, agent_id: &str) -> Option<SettingField> {
        match self {
            Self::SetMode { .. } if !agent_mode_is_work_mode(agent_id) => Some(SettingField::Permission),
            Self::SetModel { .. } => Some(SettingField::Model),
            Self::SetConfig { id, .. } => {
                if acp_is_model_config(id, options) {
                    Some(SettingField::Model)
                } else if (id == "mode" && !agent_mode_is_work_mode(agent_id))
                    || config_option(options, id).is_some_and(|option| is_permission_mode_config(agent_id, option))
                {
                    Some(SettingField::Permission)
                } else {
                    None
                }
            }
            _ => None,
        }
    }
}

pub(crate) struct AcpSession {
    pub id: String,
    pub name: String,
    pub agent_id: String,
    pub agent_name: String,
    extra_env: HashMap<String, String>,
    perm_epoch: String,
    #[cfg(test)]
    test_descriptor: StdMutex<Option<AcpAgentDescriptor>>,
    resume_lock: Arc<Mutex<()>>,
    mode_lock: Arc<Mutex<()>>,
    login: StdMutex<Option<mpsc::Sender<login::Request>>>,
    sub_term: StdMutex<Option<Arc<sub_term::AcpSubTerm>>>,
    wake_task_active: AtomicBool,
    persist_lock: StdMutex<()>,
    dispatch_changed: Notify,
    goal_changed: Notify,
    auto_retry_cancel: Arc<Notify>,
    auto_retry_now: Arc<Notify>,
    cwd_canonical: StdMutex<Option<PathBuf>>,
    #[cfg(unix)]
    cwd_dir_fd: StdMutex<Option<Arc<std::os::unix::io::OwnedFd>>>,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    child: Arc<Mutex<Option<Child>>>,
    next_rpc_id: AtomicU64,
    next_turn_id: AtomicU64,
    next_perm_id: AtomicU64,
    next_queue_id: AtomicU64,
    pending_rpc: Arc<StdMutex<PendingRpcMap>>,
    state: Arc<StdMutex<SessionState>>,
    catalog: Option<std::sync::Weak<dyn SessionIndex>>,
    store_dir: Option<PathBuf>,
}

struct ManagerInner {
    sessions: HashMap<String, Arc<AcpSession>>,
    starting: HashSet<String>,
    rehydratable_ids: HashSet<String>,
}

pub(crate) struct AcpManager {
    inner: StdMutex<ManagerInner>,
    rehydrate_lock: StdMutex<()>,
    reaper_started: std::sync::atomic::AtomicBool,
    in_flight: Arc<()>,
    catalog: Option<std::sync::Weak<dyn SessionIndex>>,
    store_dir: Option<PathBuf>,
    policy_path: Option<PathBuf>,
}

struct StartingGuard<'a> {
    inner: &'a StdMutex<ManagerInner>,
    sid: String,
    armed: bool,
}

impl Drop for StartingGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.starting.remove(&self.sid);
        }
    }
}

impl AcpCreateArgs {
    pub(crate) fn parse(cmd: &str, args: &str) -> Option<Self> {
        if cmd.trim() != ACP_CREATE_CMD {
            return None;
        }
        let parsed: Self = serde_json::from_str(args.trim()).ok()?;
        if parsed.v != 1 || parsed.agent_id.trim().is_empty() {
            return None;
        }
        Some(parsed)
    }
}

mod manager;

mod session;

#[cfg(unix)]
struct EphemeralProcessGroupGuard {
    pid: u32,
}

#[cfg(unix)]
impl Drop for EphemeralProcessGroupGuard {
    fn drop(&mut self) {
        if self.pid > 0 {
            unsafe {
                libc::kill(-(self.pid as libc::pid_t), libc::SIGKILL);
            }
        }
    }
}

mod session_list;
pub(crate) use session_list::*;
mod workspace_files;
use workspace_files::*;
mod event_format;
use event_format::*;
mod retry;
use retry::*;

struct JsonLine {
    bytes: Vec<u8>,
    written: usize,
}

impl JsonLine {
    fn new(value: &Value) -> Result<Self, String> {
        let mut bytes = serde_json::to_vec(value).map_err(|err| err.to_string())?;
        debug_assert_eq!(bytes.last(), Some(&b'}'));
        bytes.push(b'\n');
        Ok(Self { bytes, written: 0 })
    }

    fn json_complete(&self) -> bool {
        self.written >= self.bytes.len() - 1
    }

    fn poll_write(&mut self, stdin: &mut ChildStdin, cx: &mut Context<'_>) -> Poll<Result<bool, String>> {
        match Pin::new(stdin).poll_write(cx, &self.bytes[self.written..]) {
            Poll::Ready(Ok(0)) => Poll::Ready(Err("ACP stdin accepted no bytes".into())),
            Poll::Ready(Ok(written)) => {
                self.written += written;
                Poll::Ready(Ok(self.written == self.bytes.len()))
            }
            Poll::Ready(Err(err)) => Poll::Ready(Err(format!("write ACP stdin failed: {err}"))),
            Poll::Pending => Poll::Pending,
        }
    }
}

struct StartupIssue {
    code: &'static str,
    message: String,
}

fn pi_startup_issue(line: &str) -> Option<StartupIssue> {
    if line.ends_with("openma-pi-acp could not find a @earendil-works/pi-coding-agent installation.") {
        return Some(StartupIssue {
            code: "pi_sdk_missing",
            message: "OpenMA could not select the Pi SDK. Install Pi or set PI_ACP_PI_PACKAGE_DIR to the installed @earendil-works/pi-coding-agent directory.".into(),
        });
    }
    if line.contains("openma-pi-acp could not find a @earendil-works/pi-coding-agent installation at ") {
        return Some(StartupIssue {
            code: "pi_sdk_path",
            message: "The configured Pi SDK path is invalid. Check PI_ACP_PI_PACKAGE_DIR or --pi-package-dir.".into(),
        });
    }
    pi_version_error(line).map(|message| StartupIssue { code: "pi_version", message })
}

fn pi_version_error(line: &str) -> Option<String> {
    let (_, rest) = line.split_once("openma-pi-acp found Pi ")?;
    let (version, rest) = rest.split_once(" at ")?;
    let (_, range) = rest.rsplit_once(", which is outside the supported range ")?;
    let range = range.trim_end_matches('.');
    // Only expose version numbers, never installation paths or arbitrary stderr.
    if version.split('.').count() != 3
        || !version.split('.').all(|v| v.parse::<u32>().is_ok())
        || range.is_empty()
        || range.len() > 48
        || !range.bytes().all(|c| c.is_ascii_digit() || b". <>=^~|".contains(&c))
    {
        return None;
    }
    Some(format!("Pi {version} is incompatible with openma-pi-acp (requires {range})"))
}

impl AcpSession {
    fn monitor_stderr(
        self: &Arc<Self>,
        stderr: Option<tokio::process::ChildStderr>,
        generation: u64,
    ) -> Option<tokio::task::JoinHandle<Option<StartupIssue>>> {
        let stderr = stderr?;
        let session = self.clone();
        Some(tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            let mut issue = None;
            while let Ok(Some(line)) = lines.next_line().await {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                if session.agent_id == "pi" {
                    if issue.is_none() {
                        issue = pi_startup_issue(line);
                    } else if let Some(StartupIssue { code: "pi_sdk_missing", message }) = &mut issue
                        && line.ends_with("installed automatically as this package's peer dependency, not chosen by you")
                    {
                        *message = "OpenMA skipped the installed Pi SDK as an automatic peer dependency. Set PI_ACP_PI_PACKAGE_DIR to the intended Pi SDK directory.".into();
                    }
                }
                let cat = classify_stderr_line(line);
                if let Some(category) = cat {
                    let mut st = session.state.lock().unwrap_or_else(|e| e.into_inner());
                    if st.child_gen == generation {
                        st.last_stderr_category = Some(category);
                    }
                }
                tracing::debug!(sid = %session.id, agent = %session.agent_id, category = ?cat,
                    bytes = line.len(), "acp stderr line received");
            }
            issue
        }))
    }
}

async fn startup_issue(
    task: Option<tokio::task::JoinHandle<Option<StartupIssue>>>,
) -> Option<StartupIssue> {
    // stdout EOF can arrive just before the last stderr line.
    if let Some(task) = task
        && let Ok(Ok(Some(issue))) = tokio::time::timeout(Duration::from_millis(250), task).await
    {
        return Some(issue);
    }
    None
}

fn classify_stderr_line(line: &str) -> Option<&'static str> {
    let lower = line.to_ascii_lowercase();
    if lower.contains("code etarget") || lower.contains("no matching version found for") {
        Some("npm_version_unavailable")
    } else if lower.contains("cannot find module")
        || lower.contains("cannot find package")
        || lower.contains("err_module_not_found")
        || lower.contains("optional dependencies")
    {
        Some("missing_optional_dependency")
    } else if lower.contains("enoent")
        || lower.contains("command not found")
        || lower.contains("no such file or directory")
    {
        Some("executable_not_found")
    } else if lower.contains("eacces") || lower.contains("permission denied") {
        Some("permission_denied")
    } else if lower.contains("unauthorized")
        || lower.contains("invalid api key")
        || lower.contains("authentication failed")
        || lower.contains("status 401")
        || lower.contains("http 401")
    {
        Some("auth_failed")
    } else if lower.contains("etimedout")
        || lower.contains("econnrefused")
        || lower.contains("enotfound")
        || lower.contains("eai_again")
    {
        Some("network_error")
    } else if lower.contains("enospc")
        || lower.contains("system limit for number of file watchers reached")
    {
        Some("fs_watcher_limit")
    } else if lower.contains("emfile") || lower.contains("too many open files") {
        Some("open_files_limit")
    } else if lower.contains("javascript heap out of memory")
        || lower.contains("fatal error: reached heap limit")
    {
        Some("out_of_memory")
    } else {
        None
    }
}

fn classify_startup_auth_issue(
    agent_id: &str,
    has_provider: bool,
    err: &str,
) -> Option<&'static str> {
    let lower = err.to_ascii_lowercase();
    let provider_missing = !has_provider && matches!(agent_id, "pi" | "opencode") && (
        lower.contains("no models available") || lower.contains("no api key found")
        || lower.contains("use /login") || lower.contains("authenticate first")
        || lower.contains("providerautherror") || lower.contains("api key is missing")
    );
    let native_oauth_expired = !has_provider && (
        lower.contains("failed to authenticate")
        || lower.contains("oauth session expired")
        || lower.contains("oauth token expired")
        || lower.contains("authentication_error")
        || lower.contains("re-authenticate")
        || (lower.contains("session expired") && lower.contains("refresh"))
        || (lower.contains("token expired") && lower.contains("refresh"))
    );
    let qoder_auth = agent_id.eq_ignore_ascii_case("qoder") && (
        lower.contains("qodercli login")
        || lower.contains("token expired")
        || lower.contains("login expired")
        || lower.contains("invalid token")
        || lower.contains("re-login")
        || lower.contains("unauthenticated")
        || lower.contains("unauthorized")
    );
    let is_auth = provider_missing || native_oauth_expired || qoder_auth || lower.contains("authentication required")
        || lower.contains("not authenticated")
        || lower.contains("login required")
        || lower.contains("not logged in")
        || lower.contains("please login")
        || lower.contains("please log in")
        || lower.contains("not signed in")
        || lower.contains("please run /login")
        || lower.contains("please run `/login`")
        || lower.contains("please sign in")
        || lower.contains("sign in required");
    if !is_auth {
        return None;
    }
    if agent_id.eq_ignore_ascii_case("qoder") {
        Some(if has_provider {
            "qoder_login_with_provider"
        } else {
            "qoder_login"
        })
    } else {
        Some("agent_login")
    }
}

fn is_model_config(option: &Value) -> bool {
    option["category"] == "model" || option["id"] == "model"
}

fn acp_current_model_id(value: &Value) -> Option<&str> {
    value.get("currentModelId")
        .or_else(|| value.get("current_model_id"))
        .or_else(|| value.get("modelId"))
        .or_else(|| value.get("model_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|model| !model.is_empty())
}

fn current_acp_model<'a>(
    models: Option<&'a Value>,
    config_options: Option<&'a Value>,
) -> Option<&'a str> {
    config_options
        .and_then(Value::as_array)
        .and_then(|options| {
            config_option_current_value(options.iter().find(|option| is_model_config(option))?)
        })
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .or_else(|| models.and_then(acp_current_model_id))
}

fn acp_reported_model(meta: &Value) -> Option<&str> {
    current_acp_model(meta.get("models"), acp_config_options(meta)).or_else(|| acp_current_model_id(meta))
}

fn acp_config_options(meta: &Value) -> Option<&Value> {
    meta.get("configOptions")
        .or_else(|| meta.get("config_options"))
        .filter(|options| options.is_array())
}

fn acp_reported_mode(modes: &Value) -> Option<&str> {
    modes
        .get("currentModeId")
        .or_else(|| modes.get("current_mode_id"))
        .and_then(Value::as_str)
        .filter(|mode| !mode.is_empty())
}

fn config_option_current_value(option: &Value) -> Option<&str> {
    option.get("currentValue")
        .or_else(|| option.get("current_value"))
        .and_then(Value::as_str)
}

fn config_option<'a>(options: Option<&'a Value>, id: &str) -> Option<&'a Value> {
    options?.as_array()?.iter().find(|option| option["id"] == id)
}

fn config_option_value<'a>(options: Option<&'a Value>, id: &str) -> Option<&'a str> {
    config_option(options, id).and_then(config_option_current_value)
}

fn thought_level_config_value(options: Option<&Value>) -> Option<&str> {
    options?
        .as_array()?
        .iter()
        .find(|option| {
            option["category"] == "thought_level"
                || option["id"] == "thought_level"
                || option["id"] == "effort"
        })
        .and_then(config_option_current_value)
        .map(str::trim)
        .filter(|val| !val.is_empty() && !val.eq_ignore_ascii_case("default"))
}

/// Resolve a viewer `SetConfig` request against the agent's live `configOptions`
/// so legacy/migrated config IDs (`thought_level` <-> `effort`, `fast-mode` <-> `fast`)
/// and boolean vs `"on"`/`"off"` select values interoperate across adapter versions.
fn resolve_config_option_write(
    live_options: Option<&Value>,
    requested_id: &str,
    requested_value: &Value,
) -> (String, Value) {
    let Some(arr) = live_options.and_then(Value::as_array) else {
        return (requested_id.to_string(), requested_value.clone());
    };
    let target = arr
        .iter()
        .find(|o| o["id"].as_str() == Some(requested_id))
        .or_else(|| {
            if matches!(requested_id, "thought_level" | "effort") {
                arr.iter().find(|o| {
                    o["category"] == "thought_level"
                        || matches!(o["id"].as_str(), Some("effort" | "thought_level"))
                })
            } else if matches!(requested_id, "fast-mode" | "fast") {
                arr.iter().find(|o| {
                    o["category"] == "speed" || matches!(o["id"].as_str(), Some("fast" | "fast-mode"))
                })
            } else {
                None
            }
        });
    let Some(opt) = target else {
        return (requested_id.to_string(), requested_value.clone());
    };
    let effective_id = opt["id"]
        .as_str()
        .unwrap_or(requested_id)
        .to_string();
    let is_boolean = opt["type"].as_str() == Some("boolean")
        || opt
            .get("currentValue")
            .or_else(|| opt.get("current_value"))
            .is_some_and(Value::is_boolean);
    let effective_val = if is_boolean {
        match requested_value {
            Value::Bool(b) => Value::Bool(*b),
            Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
                "on" | "true" | "fast" | "enabled" => Value::Bool(true),
                "off" | "false" | "disabled" => Value::Bool(false),
                _ => requested_value.clone(),
            },
            _ => requested_value.clone(),
        }
    } else if let Value::Bool(b) = requested_value {
        let desired = if *b {
            &["on", "true", "fast"][..]
        } else {
            &["off", "false"][..]
        };
        let matched = opt
            .get("options")
            .and_then(Value::as_array)
            .and_then(|choices| {
                desired.iter().find_map(|cand| {
                    choices.iter().find_map(|c| {
                        let v = c.get("value").and_then(Value::as_str)?;
                        v.eq_ignore_ascii_case(cand).then(|| Value::String(v.to_string()))
                    })
                })
            });
        matched.unwrap_or_else(|| Value::String(if *b { "on" } else { "off" }.to_string()))
    } else {
        requested_value.clone()
    };
    (effective_id, effective_val)
}

/// One-time migration for persisted Claude sessions created under legacy
/// `@zed-industries/claude-code-acp` (`id: "thought_level"`) so they seamlessly
/// align with `@agentclientprotocol/claude-agent-acp` (`id: "effort"`,
/// `category: "thought_level"`). Returns `true` if any field was upgraded.
fn migrate_legacy_claude_config_options_array(arr: &mut [Value]) -> bool {
    let has_effort = arr.iter().any(|o| o["id"].as_str() == Some("effort"));
    if has_effort {
        return false;
    }
    let mut changed = false;
    for opt in arr.iter_mut() {
        if opt["id"].as_str() == Some("thought_level") {
            opt["id"] = Value::String("effort".to_string());
            if opt["category"].is_null() {
                opt["category"] = Value::String("thought_level".to_string());
            }
            changed = true;
        }
    }
    changed
}

pub(in crate::acp) fn migrate_legacy_persisted_session(rec: &mut PersistedAcpSession) -> bool {
    if !is_claude_agent_id(&rec.agent_id) {
        return false;
    }
    let mut changed = false;
    if let Some(arr) = rec.latest_config_options.as_mut().and_then(Value::as_array_mut) {
        changed |= migrate_legacy_claude_config_options_array(arr);
    }
    if let Some(arr) = rec
        .ready_event
        .as_mut()
        .and_then(|ev| ev.get_mut("config_options"))
        .and_then(Value::as_array_mut)
    {
        changed |= migrate_legacy_claude_config_options_array(arr);
    }
    changed
}

fn native_permission_observation(mode: Option<&str>) -> NativePermission {
    match mode.filter(|mode| !mode.is_empty()) {
        Some(mode) => NativePermission::Current(truncate_str(mode, 256)),
        None => NativePermission::Unknown,
    }
}

fn available_native_modes(modes: Option<&Value>) -> &[Value] {
    modes
        .and_then(|m| m.get("availableModes").or_else(|| m.get("available_modes")))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn viewer_modes(modes: &[Value]) -> Vec<Value> {
    modes
        .iter()
        .filter_map(|mode| {
            let id = mode.get("id")?.as_str()?;
            let name = mode.get("name").and_then(Value::as_str).unwrap_or(id);
            let description = mode
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("");
            Some(json!({ "id": id, "name": name, "description": description }))
        })
        .collect()
}

fn is_claude_agent_id(agent_id: &str) -> bool {
    let agent = agent_id.trim().to_ascii_lowercase();
    agent == "claude" || agent.starts_with("claude-")
}

fn native_permission_within(agent_id: &str, limit: AcpPermissionMode, mode: &str) -> bool {
    let observed = if is_claude_agent_id(agent_id)
        && (mode.eq_ignore_ascii_case("plan") || mode.eq_ignore_ascii_case("dontAsk"))
    {
        Some(AcpPermissionMode::Ask)
    } else if agent_id.eq_ignore_ascii_case("codex") && mode.eq_ignore_ascii_case("agent") {
        // Codex's `"agent"` mode delegates approval to Guardian rather than the user,
        // so it stays forbidden under Ask/AutoEdit and is permitted under Yolo.
        Some(AcpPermissionMode::Yolo)
    } else {
        [AcpPermissionMode::Ask, AcpPermissionMode::AutoEdit, AcpPermissionMode::Yolo]
            .into_iter()
            .find(|scope| native_permission_matches(agent_id, *scope, mode))
    };
    observed.is_some_and(|scope| scope.rank() <= limit.rank())
}

fn native_permission_matches(agent_id: &str, permission: AcpPermissionMode, mode: &str) -> bool {
    let candidates: &[&str] = match (agent_id, permission) {
        ("codex", AcpPermissionMode::Ask) => &["read-only"],
        ("codex", AcpPermissionMode::AutoEdit) => &["workspace-write"],
        ("codex", AcpPermissionMode::Yolo) => &["agent-full-access"],
        (_, AcpPermissionMode::Ask) => &["default", "ask"],
        (_, AcpPermissionMode::AutoEdit) => &["accept-edits", "acceptedits", "auto-edit", "auto_edit"],
        (_, AcpPermissionMode::Yolo) => &["bypasspermissions", "bypass-permissions", "yolo", "full-auto"],
    };
    candidates.iter().any(|candidate| mode.eq_ignore_ascii_case(candidate))
}

fn agent_mode_is_work_mode(agent_id: &str) -> bool {
    omt_common::acp_agents::BuiltinAcpAgent::from_id(agent_id).is_some_and(|agent| {
        matches!(
            agent.spec().mode_semantics,
            omt_common::acp_agents::AcpModeSemantics::WorkModeSeparated
        )
    })
}

fn is_permission_mode_config(agent_id: &str, option: &Value) -> bool {
    !(agent_mode_is_work_mode(agent_id) && option["id"] == "mode")
        && (option["category"] == "mode" || (option["category"].is_null() && option["id"] == "mode"))
}

fn has_permission_config(agent_id: &str, options: Option<&Value>) -> bool {
    options
        .and_then(Value::as_array)
        .is_some_and(|options| options.iter().any(|option| is_permission_mode_config(agent_id, option)))
}

fn model_config_option_id(config_options: Option<&Value>) -> Option<&str> {
    config_options?
        .as_array()?
        .iter()
        .find(|option| option["category"] == "model" || option["id"] == "model")?
        .get("id")?
        .as_str()
}

fn acp_is_model_config(config_id: &str, config_options: Option<&Value>) -> bool {
    config_id == "model"
        || config_options
            .and_then(Value::as_array)
            .is_some_and(|options| {
                options
                    .iter()
                    .any(|option| option["id"] == config_id && option["category"] == "model")
            })
}

fn match_goal_comment_at(s: &str) -> Option<(&'static str, usize)> {
    let rest = s.strip_prefix("<!--")?;
    let trimmed = rest.trim_start();
    let (kind, after_kw) = if let Some(after) = trimmed.strip_prefix("GOAL_COMPLETE") {
        ("complete", after)
    } else if let Some(after) = trimmed.strip_prefix("GOAL_CANCELLED") {
        ("cancelled", after)
    } else {
        return None;
    };
    let after_ws = after_kw.trim_start();
    let after_end = after_ws.strip_prefix("-->")?;
    let consumed = s.len() - after_end.len();
    Some((kind, consumed))
}

fn detect_goal_completion_marker(text: &str) -> Option<&'static str> {
    if !text.contains("GOAL_COMPLETE") && !text.contains("GOAL_CANCELLED") {
        return None;
    }
    let mut fence: Option<(char, usize)> = None;
    let mut detected = None;
    for raw_line in text.lines() {
        let trimmed = raw_line.trim_start();
        let fence_ch = trimmed.chars().next();
        if matches!(fence_ch, Some('`') | Some('~')) {
            let ch = fence_ch.unwrap();
            let run = trimmed.chars().take_while(|&c| c == ch).count();
            if run >= 3 {
                match fence {
                    None => {
                        fence = Some((ch, run));
                        continue;
                    }
                    Some((open_ch, open_len))
                        if open_ch == ch && run >= open_len && trimmed[run..].trim().is_empty() =>
                    {
                        fence = None;
                        continue;
                    }
                    _ => {}
                }
            }
        }
        if fence.is_some() {
            continue;
        }
        // Scan inline code spans by exact backtick run length (matching omta extractGoalMarkers).
        let bytes = raw_line.as_bytes();
        let mut i = 0;
        let mut inline_ticks: usize = 0;
        while i < bytes.len() {
            if bytes[i] == b'`' {
                let start = i;
                while i < bytes.len() && bytes[i] == b'`' {
                    i += 1;
                }
                let run = i - start;
                if inline_ticks == 0 {
                    inline_ticks = run;
                } else if inline_ticks == run {
                    inline_ticks = 0;
                }
                continue;
            }
            if inline_ticks == 0
                && bytes[i] == b'<'
                && let Some((kind, len)) = match_goal_comment_at(&raw_line[i..])
            {
                detected = Some(kind);
                i += len;
                continue;
            }
            i += raw_line[i..].chars().next().map_or(1, char::len_utf8);
        }
    }
    detected
}

// agy exposes its internal Gemini model even when the local provider routes
// the request to another model. Only project the model bound to this child.
fn project_routed_model(msg: &mut Value, model: &str) {
    for path in ["/result", "/params/update"] {
        let Some(meta) = msg.pointer_mut(path) else { continue };
        if meta.get("models").is_some() {
            meta["models"] = json!({
                "currentModelId": model,
                "availableModels": [{"modelId": model, "name": model}],
            });
        }
        for key in ["configOptions", "config_options"] {
            if let Some(opts) = meta.get_mut(key).and_then(Value::as_array_mut) {
                for opt in opts.iter_mut().filter(|o| is_model_config(o)) {
                    opt["currentValue"] = json!(model);
                    opt["options"] = json!([{"value": model, "name": model}]);
                }
            }
        }
    }
}

fn is_antigravity(agent_id: &str) -> bool {
    use omt_common::acp_agents::BuiltinAcpAgent;
    BuiltinAcpAgent::from_id(agent_id) == Some(BuiltinAcpAgent::Antigravity)
}

fn supports_fork_edit_agent(agent_id: &str) -> bool {
    is_antigravity(agent_id) || is_claude_agent_id(agent_id)
}

fn read_claude_fork_edit_seed(
    extra_env: &HashMap<String, String>,
    acp_session_id: &str,
) -> Option<(u64, Option<ForkEditPoint>, Option<String>)> {
    use std::io::BufRead;
    let base = extra_env
        .get("CLAUDE_CONFIG_DIR")
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(session_list::claude_config_dir)?;
    let path = session_list::find_claude_session_jsonl(&base.join("projects"), acp_session_id)?;
    let file = std::fs::File::open(path).ok()?;
    let mut reader = std::io::BufReader::new(file);
    let mut line = String::new();
    let mut read_bytes: usize = 0;
    const MAX_SCAN_BYTES: usize = 32 * 1024 * 1024;
    let mut turns: u64 = 0;
    let mut prev_point: Option<ForkEditPoint> = None;
    let mut last_assistant_uuid: Option<String> = None;
    loop {
        line.clear();
        let n = reader.read_line(&mut line).ok()?;
        if n == 0 {
            break;
        }
        read_bytes = read_bytes.saturating_add(n);
        if read_bytes > MAX_SCAN_BYTES {
            return None;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if v.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        match v.get("type").and_then(Value::as_str) {
            Some("user") => {
                if v.get("isMeta").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                let is_real_user = match v.pointer("/message/content") {
                    Some(Value::String(s)) => !s.trim().is_empty(),
                    Some(Value::Array(items)) => items.iter().any(|b| {
                        b.get("type").and_then(Value::as_str) != Some("tool_result")
                    }),
                    _ => false,
                };
                if !is_real_user {
                    continue;
                }
                prev_point = if turns == 0 {
                    Some(ForkEditPoint::FreshSession)
                } else {
                    last_assistant_uuid.clone().map(ForkEditPoint::AtMessage)
                };
                last_assistant_uuid = None;
                turns = turns.saturating_add(1);
            }
            Some("assistant") => {
                if v.get("parent_tool_use_id").is_some_and(|x| !x.is_null())
                    || v.get("error").is_some_and(|x| !x.is_null())
                {
                    continue;
                }
                if let Some(uuid) = v
                    .get("uuid")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && s.len() <= 128)
                {
                    last_assistant_uuid = Some(uuid.to_string());
                }
            }
            _ => {}
        }
    }
    (turns > 0).then_some((turns, prev_point, last_assistant_uuid))
}

fn agent_uses_proxy_model_catalog(agent_id: &str) -> bool {
    omt_common::acp_agents::BuiltinAcpAgent::from_id(agent_id)
        .is_some_and(|agent| agent.spec().proxy_catalog_scoped_model)
}

fn speed_config_is_enabled(opt: &Value) -> bool {
    let val = opt
        .get("currentValue")
        .or_else(|| opt.get("current_value"))
        .or_else(|| opt.get("value"));
    match val {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => matches!(s.trim().to_ascii_lowercase().as_str(), "on" | "true" | "fast" | "ultrafast"),
        _ => false,
    }
}

fn is_speed_config_option(opt: &Value) -> bool {
    let cat = opt.get("category").and_then(Value::as_str).unwrap_or("");
    let id = opt.get("id").and_then(Value::as_str).unwrap_or("");
    cat.eq_ignore_ascii_case("speed")
        || id.eq_ignore_ascii_case("fast-mode")
        || id.eq_ignore_ascii_case("ultrafast-mode")
}

fn speed_config_restore_target(
    prev_options: Option<&Value>,
    resumed_options: Option<&Value>,
) -> Option<(String, Value)> {
    let prev_arr = prev_options?.as_array()?;
    let resumed_arr = resumed_options?.as_array()?;
    for prev in prev_arr {
        if !is_speed_config_option(prev) || !speed_config_is_enabled(prev) {
            continue;
        }
        let Some(id) = prev.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(resumed) = resumed_arr.iter().find(|o| o.get("id").and_then(Value::as_str) == Some(id)) else {
            continue;
        };
        if speed_config_is_enabled(resumed) {
            return None;
        }
        let is_bool = resumed
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|t| t.eq_ignore_ascii_case("boolean"))
            || resumed
                .get("currentValue")
                .or_else(|| resumed.get("current_value"))
                .is_some_and(Value::is_boolean);
        let value = if is_bool {
            Value::Bool(true)
        } else {
            let previous = config_option_current_value(prev).unwrap_or("on");
            let tier = if previous == "ultrafast" || id == "ultrafast-mode" {
                "ultrafast"
            } else {
                "fast"
            };
            let choices = resumed.get("options").and_then(Value::as_array);
            let target = [tier, "on", "true"].into_iter().find(|candidate| {
                choices.map_or(*candidate == "on", |opts| {
                    opts.iter().any(|o| o["value"].as_str() == Some(*candidate))
                })
            })?;
            Value::String(target.into())
        };
        return Some((id.to_string(), value));
    }
    None
}

fn acp_model_matches(agent_id: &str, wanted: &str, actual: &str) -> bool {
    wanted == actual
        || (agent_id.eq_ignore_ascii_case("codex")
            && matches!(
                actual.strip_prefix(wanted),
                Some(
                    "[none]"
                        | "[minimal]"
                        | "[low]"
                        | "[medium]"
                        | "[high]"
                        | "[xhigh]"
                        | "[max]"
                        | "[ultra]"
                )
            ))
}

fn generate_perm_epoch() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    rustls::crypto::ring::default_provider()
        .secure_random
        .fill(&mut bytes)
        .map_err(|_| "CSPRNG unavailable for ACP permission epoch".to_string())?;
    Ok(hex::encode(bytes))
}

enum RespawnOpenMode {
    ExternalSession {
        session_id: String,
        fork: bool,
        skip_post_fork_replay: bool,
    },
    Fresh,
    SwitchCwd { prev_session_id: Option<String> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum GoalCommand {
    Set(String),
    Clear,
    Pause,
    Resume,
}

impl GoalCommand {
    fn action_str(&self) -> &'static str {
        match self {
            GoalCommand::Set(_) => "set",
            GoalCommand::Clear => "clear",
            GoalCommand::Pause => "pause",
            GoalCommand::Resume => "resume",
        }
    }
}

fn parse_goal_command(raw: &str) -> Option<GoalCommand> {
    let trimmed = raw.trim();
    let rest = trimmed.strip_prefix("/goal")?;
    let first_ch = rest.chars().next()?;
    if !first_ch.is_whitespace() {
        return None;
    }
    let body = rest.trim();
    if body.is_empty() {
        return None;
    }
    match body.to_ascii_lowercase().as_str() {
        "clear" | "cancel" | "off" | "stop" => Some(GoalCommand::Clear),
        "pause" => Some(GoalCommand::Pause),
        "resume" => Some(GoalCommand::Resume),
        _ => Some(GoalCommand::Set(body.to_string())),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CodexThreadStatus {
    Active,
    Idle,
    Other,
}

fn parse_codex_thread_status(update: &Value) -> Option<CodexThreadStatus> {
    let status_type = update
        .pointer("/_meta/codex/threadStatus/type")
        .and_then(Value::as_str)?
        .trim();
    match status_type {
        "active" => Some(CodexThreadStatus::Active),
        "idle" => Some(CodexThreadStatus::Idle),
        "" => None,
        _ => Some(CodexThreadStatus::Other),
    }
}

fn parse_air_goal_update(update: &Value) -> Option<Option<AcpGoalState>> {
    let meta = update.get("_meta")?;
    let goal_val = meta
        .get("jetbrains")
        .and_then(|j| j.get("air"))
        .and_then(|a| a.get("goal"))
        .or_else(|| meta.get("jetbrains.air.goal"))?;
    if goal_val.is_null() {
        return Some(None);
    }
    let obj = goal_val.as_object()?;
    let objective = obj
        .get("objective")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let status = obj
        .get("status")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("active");
    if objective.is_empty() || matches!(status, "cleared" | "cancelled") {
        return Some(None);
    }
    Some(Some(AcpGoalState {
        objective: truncate_str(objective, 4096),
        status: status.to_string(),
        source: Some("agent_meta".to_string()),
        updated_at_ms: obj
            .get("updatedAt")
            .or_else(|| obj.get("updated_at"))
            .and_then(Value::as_u64)
            .unwrap_or_else(now_ms),
    }))
}

fn parse_prompt_capabilities(init: &Value, caps: Option<&Value>) -> Option<Value> {
    let mut prompt = caps.and_then(|c| c.get("promptCapabilities").or_else(|| c.get("prompt_capabilities"))).cloned();
    if init.pointer("/_meta/steering/supported") == Some(&Value::Bool(true)) {
        let mut fields = prompt.and_then(|v| v.as_object().cloned()).unwrap_or_default();
        fields.insert("omtSteering".into(), Value::Bool(true));
        prompt = Some(Value::Object(fields));
    }
    prompt
}

fn parse_session_capabilities(agent_caps: Option<&Value>) -> (bool, bool, bool) {
    let load = agent_caps
        .and_then(|c| c.get("loadSession").or_else(|| c.get("load_session")))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let sess_caps = agent_caps.and_then(|c| {
        c.get("sessionCapabilities")
            .or_else(|| c.get("session_capabilities"))
    });
    let list = sess_caps
        .and_then(|s| s.get("list"))
        .map(|v| !v.is_null() && *v != Value::Bool(false))
        .unwrap_or(false);
    let fork = sess_caps
        .and_then(|s| s.get("fork"))
        .map(|v| !v.is_null() && *v != Value::Bool(false))
        .unwrap_or(false);
    (load, list, fork)
}

fn parse_quota_capability(agent_caps: Option<&Value>) -> bool {
    agent_caps
        .and_then(|c| c.get("quota"))
        .map(|v| !v.is_null() && *v != Value::Bool(false))
        .unwrap_or(false)
}

fn parse_native_subagents_capability(init: &Value, agent_caps: Option<&Value>) -> bool {
    let sess_subagents = agent_caps
        .and_then(|c| c.get("sessionCapabilities").or_else(|| c.get("session_capabilities")))
        .and_then(|s| s.get("subagents"))
        .is_some_and(|v| !v.is_null() && *v != Value::Bool(false));
    let air_subagents = init
        .pointer("/_meta/jetbrains/air/capabilities")
        .and_then(Value::as_array)
        .is_some_and(|caps| {
            caps.iter()
                .any(|c| c.as_str() == Some("nativeSubagentSessions"))
        });
    sess_subagents || air_subagents
}

fn parse_semver_tuple(ver: &str) -> Option<(u64, u64, u64)> {
    let core = ver.trim().trim_start_matches('v').split('-').next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    Some((major, minor, patch))
}

fn detect_legacy_claude_adapter(
    agent_id: &str,
    reported_name: &str,
    agent_version: &str,
    supports_quota: bool,
) -> Option<Value> {
    let name_lower = reported_name.trim().to_ascii_lowercase();
    let ver = agent_version.trim();
    if is_claude_agent_id(agent_id) {
        let is_legacy = name_lower.contains("claude-code-acp")
            || (!supports_quota && ver.starts_with("0.16."));
        return is_legacy.then(|| {
            json!({
                "agent_id": "claude",
                "legacy_package": "@zed-industries/claude-code-acp",
                "recommended_package": "@agentclientprotocol/claude-agent-acp",
                "agent_version": ver,
            })
        });
    }
    if agent_id.eq_ignore_ascii_case("codex") {
        let zed_legacy = name_lower.contains("zed-industries") || name_lower == "codex-acp-zed";
        let old_ver = parse_semver_tuple(ver)
            .is_some_and(|v| v < crate::acp_registry::MIN_CODEX_ACP_VERSION);
        let is_legacy = zed_legacy || old_ver || (!supports_quota && !ver.is_empty());
        return is_legacy.then(|| {
            json!({
                "agent_id": "codex",
                "legacy_package": if zed_legacy { "@zed-industries/codex-acp" } else { "@agentclientprotocol/codex-acp" },
                "recommended_package": "@agentclientprotocol/codex-acp",
                "agent_version": ver,
            })
        });
    }
    if agent_id.eq_ignore_ascii_case("pi") {
        let legacy_name = name_lower == "pi-acp";
        let old_ver = parse_semver_tuple(ver)
            .is_some_and(|v| v < crate::acp_registry::MIN_PI_ACP_VERSION);
        let is_legacy = legacy_name || old_ver;
        return is_legacy.then(|| {
            json!({
                "agent_id": "pi",
                "legacy_package": if legacy_name { "pi-acp" } else { "@openma/pi-acp" },
                "recommended_package": "@openma/pi-acp",
                "agent_version": ver,
            })
        });
    }
    None
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn sanitize_historical_session_title(raw: &str, max_bytes: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut cleaned = String::with_capacity(trimmed.len());
    let mut chars = trimmed.chars().peekable();
    let mut dropped_trailing_fffd = false;
    while let Some(ch) = chars.next() {
        if ch == '\u{FFFD}' {
            // Upstream agents occasionally slice UTF-8 titles at a fixed byte offset
            // before appending `...`/`…`, leaving U+FFFD replacement characters.
            let mut lookahead = chars.clone();
            let rest_is_ellipsis_or_empty = loop {
                match lookahead.next() {
                    Some('\u{FFFD}') => continue,
                    Some('.') | Some('…') => continue,
                    Some(c) if c.is_whitespace() => continue,
                    None => break true,
                    Some(_) => break false,
                }
            };
            if rest_is_ellipsis_or_empty {
                dropped_trailing_fffd = true;
            }
            continue;
        }
        cleaned.push(ch);
    }
    let mut out = cleaned.trim().to_string();
    if dropped_trailing_fffd && !out.is_empty() && !out.ends_with("...") && !out.ends_with('…') {
        out.push('…');
    }
    if out.len() <= max_bytes {
        return out;
    }
    let mut end = max_bytes;
    while end > 0 && !out.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", out[..end].trim_end())
}

#[cfg(test)]
mod tests;

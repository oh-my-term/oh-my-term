//! Per-device ACP idle sleep timeout and adaptive memory-budget eviction policy.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::Path;

pub(crate) const DEFAULT_IDLE_SLEEP_SECS: u64 = 3600;
pub(crate) const MIN_NONZERO_IDLE_SLEEP_SECS: u64 = 60;
pub(crate) const MAX_IDLE_SLEEP_SECS: u64 = 7 * 86_400;

pub(crate) const DEFAULT_MEMORY_BUDGET_PCT: u8 = 20;
pub(crate) const MIN_NONZERO_MEMORY_BUDGET_PCT: u8 = 5;
pub(crate) const MAX_MEMORY_BUDGET_PCT: u8 = 80;

/// Default automatic retry attempts on transient ACP turn errors.
/// `-1` = unlimited, `0` = disabled, `1..=MAX_AUTO_RETRIES` = bounded retries.
pub(crate) const DEFAULT_MAX_AUTO_RETRIES: i32 = 10;
pub(crate) const MAX_AUTO_RETRIES: i32 = 1000;

pub(crate) const MEMORY_LOW_WATERMARK_PCT: u64 = 85;
pub(crate) const MEMORY_MIN_IDLE_GUARD_SECS: u64 = 60;
const MAX_POLICY_AGENTS: usize = 32;
const MAX_KNOWN_MODELS_PER_AGENT: usize = 40;
const MAX_POLICY_STR_LEN: usize = 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AcpAgentSelection {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub provider_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model_id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AcpKnownModel {
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
}

fn default_permission_mode() -> String {
    "inherit".to_string()
}

fn normalize_permission_mode(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "ask" => "ask".to_string(),
        "auto_edit" => "auto_edit".to_string(),
        "yolo" => "yolo".to_string(),
        _ => "inherit".to_string(),
    }
}

fn trim_capped(raw: &str, max_chars: usize) -> String {
    raw.trim().chars().take(max_chars).collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AcpPolicy {
    /// Seconds of inactivity before an idle resumable ACP agent process is put
    /// to sleep. `0` disables time-based auto-sleep.
    #[serde(default = "default_idle_sleep_secs")]
    pub idle_sleep_secs: u64,
    /// Maximum share of total system RAM (percentage, 5..=80) allowed for all
    /// live ACP agent process trees combined before LRU idle eviction kicks in.
    /// `0` disables memory-pressure eviction.
    #[serde(default = "default_memory_budget_pct")]
    pub memory_budget_pct: u8,
    /// Maximum automatic retry attempts on transient ACP turn errors across all agents.
    /// `-1` = unlimited, `0` = disabled, `1..=1000` = N retries (default: 10).
    #[serde(default = "default_max_auto_retries")]
    pub max_auto_retries: i32,
    /// Per-device default ACP permission tier (`inherit` | `ask` | `auto_edit` | `yolo`).
    #[serde(default = "default_permission_mode")]
    pub permission_mode: String,
    /// Default working directory pre-filled for new Agent sessions on this device.
    #[serde(default)]
    pub default_cwd: String,
    /// Prefer reusing the last-selected provider & model per agent on this device.
    #[serde(default)]
    pub use_last_selection: bool,
    #[serde(default)]
    pub agent_proxy: BTreeMap<String, bool>,
    /// Explicit default provider & model per agent ID.
    #[serde(default)]
    pub agent_defaults: BTreeMap<String, AcpAgentSelection>,
    /// Most recently used provider & model per agent ID.
    #[serde(default)]
    pub last_selections: BTreeMap<String, AcpAgentSelection>,
    /// Observed available models per agent ID so any omtn client can show a model dropdown.
    #[serde(default)]
    pub known_models: BTreeMap<String, Vec<AcpKnownModel>>,
}

fn default_idle_sleep_secs() -> u64 {
    DEFAULT_IDLE_SLEEP_SECS
}

fn default_memory_budget_pct() -> u8 {
    DEFAULT_MEMORY_BUDGET_PCT
}

fn default_max_auto_retries() -> i32 {
    DEFAULT_MAX_AUTO_RETRIES
}

pub(crate) fn validate_auto_retry_limit(v: i32) -> Result<i32, String> {
    if v == -1 || (0..=MAX_AUTO_RETRIES).contains(&v) {
        Ok(v)
    } else {
        Err(format!(
            "max_auto_retries must be -1 (unlimited), 0 (disabled), or between 1 and {MAX_AUTO_RETRIES}"
        ))
    }
}

impl Default for AcpPolicy {
    fn default() -> Self {
        Self {
            idle_sleep_secs: DEFAULT_IDLE_SLEEP_SECS,
            memory_budget_pct: DEFAULT_MEMORY_BUDGET_PCT,
            max_auto_retries: DEFAULT_MAX_AUTO_RETRIES,
            permission_mode: default_permission_mode(),
            default_cwd: String::new(),
            use_last_selection: false,
            agent_proxy: BTreeMap::new(),
            agent_defaults: BTreeMap::new(),
            last_selections: BTreeMap::new(),
            known_models: BTreeMap::new(),
        }
    }
}

fn sanitize_selection_map(
    map: BTreeMap<String, AcpAgentSelection>,
) -> BTreeMap<String, AcpAgentSelection> {
    let mut out = BTreeMap::new();
    for (k, v) in map {
        let key = trim_capped(&k, 64);
        if key.is_empty() {
            continue;
        }
        let provider_id = trim_capped(&v.provider_id, 128);
        let model_id = trim_capped(&v.model_id, 256);
        if provider_id.is_empty() && model_id.is_empty() {
            continue;
        }
        out.insert(key, AcpAgentSelection { provider_id, model_id });
        if out.len() >= MAX_POLICY_AGENTS {
            break;
        }
    }
    out
}

fn sanitize_known_models_map(
    map: BTreeMap<String, Vec<AcpKnownModel>>,
) -> BTreeMap<String, Vec<AcpKnownModel>> {
    let mut out = BTreeMap::new();
    for (k, models) in map {
        let key = trim_capped(&k, 64);
        if key.is_empty() {
            continue;
        }
        let mut seen = HashSet::new();
        let mut cleaned = Vec::new();
        for m in models {
            let id = trim_capped(&m.id, 256);
            if id.is_empty() || !seen.insert(id.clone()) {
                continue;
            }
            let name = trim_capped(&m.name, 256);
            cleaned.push(AcpKnownModel {
                name: if name.is_empty() { id.clone() } else { name },
                id,
            });
            if cleaned.len() >= MAX_KNOWN_MODELS_PER_AGENT {
                break;
            }
        }
        if !cleaned.is_empty() {
            out.insert(key, cleaned);
            if out.len() >= MAX_POLICY_AGENTS {
                break;
            }
        }
    }
    out
}

impl AcpPolicy {
    pub(crate) fn validate(mut self) -> Result<Self, String> {
        if self.idle_sleep_secs != 0
            && !(MIN_NONZERO_IDLE_SLEEP_SECS..=MAX_IDLE_SLEEP_SECS).contains(&self.idle_sleep_secs)
        {
            return Err(format!(
                "idle_sleep_secs must be 0 (unlimited) or between {MIN_NONZERO_IDLE_SLEEP_SECS} and {MAX_IDLE_SLEEP_SECS}"
            ));
        }
        if self.memory_budget_pct != 0
            && !(MIN_NONZERO_MEMORY_BUDGET_PCT..=MAX_MEMORY_BUDGET_PCT)
                .contains(&self.memory_budget_pct)
        {
            return Err(format!(
                "memory_budget_pct must be 0 (disabled) or between {MIN_NONZERO_MEMORY_BUDGET_PCT} and {MAX_MEMORY_BUDGET_PCT}"
            ));
        }
        self.max_auto_retries = validate_auto_retry_limit(self.max_auto_retries)?;
        self.permission_mode = normalize_permission_mode(&self.permission_mode);
        self.default_cwd = trim_capped(&self.default_cwd, MAX_POLICY_STR_LEN);
        self.agent_proxy = self.agent_proxy.into_iter()
            .filter(|(id, _)| !id.trim().is_empty() && id.len() <= 64)
            .take(MAX_POLICY_AGENTS).collect();
        self.agent_defaults = sanitize_selection_map(self.agent_defaults);
        self.last_selections = sanitize_selection_map(self.last_selections);
        self.known_models = sanitize_known_models_map(self.known_models);
        Ok(self)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct AcpMemoryStats {
    pub total_system_bytes: u64,
    pub budget_bytes: u64,
    pub active_rss_bytes: u64,
    pub awake_sessions: usize,
    pub keep_alive_sessions: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct EvictionCandidate {
    pub id: String,
    pub last_activity_ms: u64,
    pub rss_bytes: u64,
    pub eligible: bool,
    pub keep_alive: bool,
}

/// Minimum idle time the final eviction guard must confirm for a planned
/// eviction reason.
pub(crate) fn eviction_idle_ms(policy: &AcpPolicy, reason: &str) -> u64 {
    let secs = if reason == "idle_timeout" {
        policy.idle_sleep_secs
    } else if policy.idle_sleep_secs > 0 {
        policy.idle_sleep_secs.min(MEMORY_MIN_IDLE_GUARD_SECS)
    } else {
        MEMORY_MIN_IDLE_GUARD_SECS
    };
    secs.saturating_mul(1000)
}

/// Read persisted per-device ACP policy. When no policy file exists yet, falls
/// back to the legacy `OMT_ACP_IDLE_SLEEP_SECS` environment override before
/// returning defaults (1 hour idle sleep, 20% system memory budget).
pub(crate) fn read_acp_policy_at(path: &Path) -> AcpPolicy {
    if let Ok(raw) = std::fs::read_to_string(path)
        && let Ok(parsed) = serde_json::from_str::<AcpPolicy>(&raw)
        && let Ok(valid) = parsed.validate()
    {
        return valid;
    }
    let mut policy = AcpPolicy::default();
    if let Ok(raw) = std::env::var("OMT_ACP_IDLE_SLEEP_SECS")
        && let Ok(secs) = raw.trim().parse::<u64>()
    {
        policy.idle_sleep_secs = secs;
    }
    policy
}

pub(crate) fn write_acp_policy_at(path: &Path, policy: AcpPolicy) -> Result<AcpPolicy, String> {
    let valid = policy.validate()?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create policy dir {}: {e}", parent.display()))?;
    }
    let bytes = serde_json::to_vec_pretty(&valid)
        .map_err(|e| format!("cannot serialize acp policy: {e}"))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, bytes)
        .map_err(|e| format!("cannot write acp policy {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path)
        .map_err(|e| format!("cannot commit acp policy {}: {e}", path.display()))?;
    Ok(valid)
}

/// Pure eviction planner: decides which awake sessions to sleep and why.
/// Returns `(session_id, reason)` pairs where `reason` is `"idle_timeout"` or
/// `"memory_pressure"`.
pub(crate) fn plan_evictions(
    policy: AcpPolicy,
    total_system_bytes: u64,
    now_ms: u64,
    candidates: &[EvictionCandidate],
) -> Vec<(String, &'static str)> {
    let mut evicted: Vec<(String, &'static str)> = Vec::new();
    let mut evicted_ids: HashSet<&str> = HashSet::new();
    let mut remaining_rss: u64 = candidates.iter().map(|c| c.rss_bytes).sum();

    if policy.idle_sleep_secs > 0 {
        let idle_ms = policy.idle_sleep_secs.saturating_mul(1000);
        for c in candidates {
            if c.eligible
                && !c.keep_alive
                && now_ms.saturating_sub(c.last_activity_ms) >= idle_ms
            {
                evicted.push((c.id.clone(), "idle_timeout"));
                evicted_ids.insert(c.id.as_str());
                remaining_rss = remaining_rss.saturating_sub(c.rss_bytes);
            }
        }
    }

    if policy.memory_budget_pct > 0 && total_system_bytes > 0 {
        let high = total_system_bytes
            .saturating_mul(policy.memory_budget_pct as u64)
            / 100;
        let low = high.saturating_mul(MEMORY_LOW_WATERMARK_PCT) / 100;
        if remaining_rss > high {
            let min_idle_ms = eviction_idle_ms(&policy, "memory_pressure");
            let mut pool: Vec<&EvictionCandidate> = candidates
                .iter()
                .filter(|c| {
                    c.eligible
                        && !c.keep_alive
                        && !evicted_ids.contains(c.id.as_str())
                        && now_ms.saturating_sub(c.last_activity_ms) >= min_idle_ms
                })
                .collect();
            // LRU first; tie-break by larger RSS so fewer sessions need sleeping.
            pool.sort_by(|a, b| {
                a.last_activity_ms
                    .cmp(&b.last_activity_ms)
                    .then_with(|| b.rss_bytes.cmp(&a.rss_bytes))
            });
            for c in pool {
                if remaining_rss <= low {
                    break;
                }
                evicted.push((c.id.clone(), "memory_pressure"));
                remaining_rss = remaining_rss.saturating_sub(c.rss_bytes);
            }
        }
    }

    evicted
}

pub(crate) fn compute_memory_stats(
    policy: AcpPolicy,
    total_system_bytes: u64,
    awake_pids_and_keep_alive: &[(u32, bool)],
    rss_by_root: &HashMap<u32, u64>,
) -> AcpMemoryStats {
    let budget_bytes = if policy.memory_budget_pct > 0 {
        total_system_bytes.saturating_mul(policy.memory_budget_pct as u64) / 100
    } else {
        0
    };
    let mut active_rss_bytes = 0u64;
    let mut keep_alive_sessions = 0usize;
    for &(pid, keep_alive) in awake_pids_and_keep_alive {
        if keep_alive {
            keep_alive_sessions += 1;
        }
        if pid > 0 {
            active_rss_bytes = active_rss_bytes.saturating_add(rss_by_root.get(&pid).copied().unwrap_or(0));
        }
    }
    AcpMemoryStats {
        total_system_bytes,
        budget_bytes,
        active_rss_bytes,
        awake_sessions: awake_pids_and_keep_alive.len(),
        keep_alive_sessions,
    }
}

pub(crate) fn system_total_memory_bytes() -> u64 {
    #[cfg(target_os = "linux")]
    {
        if let Ok(text) = std::fs::read_to_string("/proc/meminfo") {
            for line in text.lines() {
                if let Some(rest) = line.strip_prefix("MemTotal:")
                    && let Some(kb) = rest.split_whitespace().next().and_then(|s| s.parse::<u64>().ok())
                {
                    return kb.saturating_mul(1024);
                }
            }
        }
        0
    }
    #[cfg(target_os = "macos")]
    {
        let mut mib = [libc::CTL_HW, libc::HW_MEMSIZE];
        let mut mem: u64 = 0;
        let mut len = std::mem::size_of::<u64>();
        let ok = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                2,
                (&mut mem as *mut u64).cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if ok == 0 { mem } else { 0 }
    }
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        if unsafe { GlobalMemoryStatusEx(&mut status) } != 0 {
            status.ullTotalPhys
        } else {
            0
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        0
    }
}

/// Sample total Resident Set Size (RSS) in bytes for each root PID including
/// all descendant processes (e.g. `npm exec` -> `node` -> `claude`/MCP servers).
pub(crate) fn sample_process_tree_rss_bytes(root_pids: &[u32]) -> HashMap<u32, u64> {
    let mut out = HashMap::new();
    let roots: Vec<u32> = root_pids.iter().copied().filter(|&p| p > 0).collect();
    if roots.is_empty() {
        return out;
    }

    let (children_map, rss_map) = snapshot_os_process_table();
    for root in roots {
        let mut total = 0u64;
        let mut visited = HashSet::new();
        let mut queue = VecDeque::new();
        queue.push_back(root);
        visited.insert(root);
        while let Some(pid) = queue.pop_front() {
            if let Some(&rss) = rss_map.get(&pid) {
                total = total.saturating_add(rss);
            }
            if let Some(kids) = children_map.get(&pid) {
                for &child in kids {
                    if visited.insert(child) {
                        queue.push_back(child);
                    }
                }
            }
        }
        out.insert(root, total);
    }
    out
}

fn snapshot_os_process_table() -> (HashMap<u32, Vec<u32>>, HashMap<u32, u64>) {
    #[cfg(target_os = "linux")]
    {
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        let mut rss: HashMap<u32, u64> = HashMap::new();
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as u64;
        let Ok(rd) = std::fs::read_dir("/proc") else {
            return (children, rss);
        };
        for entry in rd.flatten() {
            let name = entry.file_name();
            let Some(pid) = name.to_str().and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            let stat_path = entry.path().join("stat");
            let Ok(stat) = std::fs::read_to_string(&stat_path) else {
                continue;
            };
            let Some(rparen) = stat.rfind(')') else {
                continue;
            };
            let after = stat.get(rparen + 2..).unwrap_or("");
            let fields: Vec<&str> = after.split_whitespace().collect();
            // After ") ": [0]=state, [1]=ppid, ..., [21]=rss (24th overall field)
            if let Some(ppid) = fields.get(1).and_then(|s| s.parse::<u32>().ok()) {
                children.entry(ppid).or_default().push(pid);
            }
            if let Some(rss_pages) = fields.get(21).and_then(|s| s.parse::<u64>().ok()) {
                rss.insert(pid, rss_pages.saturating_mul(page_size));
            }
        }
        (children, rss)
    }
    #[cfg(target_os = "macos")]
    {
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        let mut rss: HashMap<u32, u64> = HashMap::new();
        let Ok(output) = std::process::Command::new("ps")
            .args(["-axo", "pid=,ppid=,rss="])
            .output()
        else {
            return (children, rss);
        };
        let text = String::from_utf8_lossy(&output.stdout);
        for line in text.lines() {
            let mut parts = line.split_whitespace();
            let (Some(pid), Some(ppid), Some(kb)) = (
                parts.next().and_then(|s| s.parse::<u32>().ok()),
                parts.next().and_then(|s| s.parse::<u32>().ok()),
                parts.next().and_then(|s| s.parse::<u64>().ok()),
            ) else {
                continue;
            };
            children.entry(ppid).or_default().push(pid);
            rss.insert(pid, kb.saturating_mul(1024));
        }
        (children, rss)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        (HashMap::new(), HashMap::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_defaults_and_validation_bounds() {
        let def = AcpPolicy::default();
        assert_eq!(def.idle_sleep_secs, 3600);
        assert_eq!(def.memory_budget_pct, 20);
        assert!(def.validate().is_ok());

        // 1 minute and unlimited (0) are valid; 30s is rejected.
        assert!(AcpPolicy { idle_sleep_secs: 60, memory_budget_pct: 5, ..Default::default() }.validate().is_ok());
        assert!(AcpPolicy { idle_sleep_secs: 0, memory_budget_pct: 0, ..Default::default() }.validate().is_ok());
        assert!(AcpPolicy { idle_sleep_secs: 30, memory_budget_pct: 20, ..Default::default() }.validate().is_err());
        assert!(AcpPolicy { idle_sleep_secs: 3600, memory_budget_pct: 3, ..Default::default() }.validate().is_err());
        assert!(AcpPolicy { idle_sleep_secs: 3600, memory_budget_pct: 90, ..Default::default() }.validate().is_err());
    }

    #[test]
    fn policy_persists_roundtrip_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("acp-policy.json");
        let mut agent_defaults = BTreeMap::new();
        agent_defaults.insert(
            "claude".to_string(),
            AcpAgentSelection {
                provider_id: "glm".to_string(),
                model_id: "glm-5".to_string(),
            },
        );
        let mut known_models = BTreeMap::new();
        known_models.insert(
            "claude".to_string(),
            vec![AcpKnownModel {
                id: "claude-opus-4-6".to_string(),
                name: "Claude Opus 4.6".to_string(),
            }],
        );
        let saved = write_acp_policy_at(
            &path,
            AcpPolicy {
                idle_sleep_secs: 180,
                memory_budget_pct: 35,
                max_auto_retries: 25,
                permission_mode: "yolo".to_string(),
                default_cwd: "/home/dev/work".to_string(),
                use_last_selection: true,
                agent_proxy: BTreeMap::from([("codex".into(), false)]),
                agent_defaults,
                last_selections: BTreeMap::new(),
                known_models,
            },
        )
        .unwrap();
        assert_eq!(saved.idle_sleep_secs, 180);
        assert_eq!(saved.memory_budget_pct, 35);
        assert_eq!(saved.permission_mode, "yolo");
        assert_eq!(saved.default_cwd, "/home/dev/work");
        assert!(saved.use_last_selection);
        assert_eq!(read_acp_policy_at(&path), saved);

        // Legacy 2-field acp-policy.json still loads cleanly with defaults for new fields.
        let legacy_path = dir.path().join("legacy-policy.json");
        std::fs::write(&legacy_path, r#"{"idle_sleep_secs":600,"memory_budget_pct":30}"#).unwrap();
        let legacy = read_acp_policy_at(&legacy_path);
        assert_eq!(legacy.idle_sleep_secs, 600);
        assert_eq!(legacy.memory_budget_pct, 30);
        assert_eq!(legacy.permission_mode, "inherit");
        assert!(legacy.default_cwd.is_empty());
        assert!(!legacy.use_last_selection);
    }

    #[test]
    fn plan_evictions_respects_timeout_memory_hysteresis_lru_and_keep_alive() {
        let now = 10_000_000u64;
        let total_ram = 10 * 1024 * 1024 * 1024u64; // 10 GiB -> 20% high = 2 GiB, low = 1.7 GiB
        let policy = AcpPolicy {
            idle_sleep_secs: 3600,
            memory_budget_pct: 20,
            ..Default::default()
        };
        let gb = 1024 * 1024 * 1024u64;
        let candidates = vec![
            // Timed out (> 1h) -> idle_timeout
            EvictionCandidate {
                id: "timed-out".into(),
                last_activity_ms: now - 4_000_000,
                rss_bytes: gb / 2,
                eligible: true,
                keep_alive: false,
            },
            // Keep-alive exempt even when timed out and huge
            EvictionCandidate {
                id: "pinned".into(),
                last_activity_ms: now - 9_000_000,
                rss_bytes: gb,
                eligible: true,
                keep_alive: true,
            },
            // Too fresh (idle 10s < 60s guard) -> protected from memory eviction
            EvictionCandidate {
                id: "fresh".into(),
                last_activity_ms: now - 10_000,
                rss_bytes: gb / 2,
                eligible: true,
                keep_alive: false,
            },
            // Oldest eligible under budget pressure -> evicted first
            EvictionCandidate {
                id: "lru-old".into(),
                last_activity_ms: now - 500_000,
                rss_bytes: gb / 2,
                eligible: true,
                keep_alive: false,
            },
            // Newer eligible -> evicted second to reach <= 1.7 GiB low watermark (2.5 -> 2.0 -> 1.5 <= 1.7)
            EvictionCandidate {
                id: "lru-mid".into(),
                last_activity_ms: now - 200_000,
                rss_bytes: gb / 2,
                eligible: true,
                keep_alive: false,
            },
        ];

        let plan = plan_evictions(policy, total_ram, now, &candidates);
        assert_eq!(
            plan,
            vec![
                ("timed-out".to_string(), "idle_timeout"),
                ("lru-old".to_string(), "memory_pressure"),
                ("lru-mid".to_string(), "memory_pressure"),
            ]
        );
    }

    #[test]
    fn plan_evictions_skips_ineligible_for_timeout_and_memory_pressure() {
        let now = 10_000_000u64;
        let total_ram = 10 * 1024 * 1024 * 1024u64;
        let gb = 1024 * 1024 * 1024u64;
        let policy = AcpPolicy {
            idle_sleep_secs: 3600,
            memory_budget_pct: 20,
            ..Default::default()
        };
        let candidates = vec![
            EvictionCandidate {
                id: "busy".into(),
                last_activity_ms: now - 5_000_000,
                rss_bytes: gb,
                eligible: false,
                keep_alive: false,
            },
            EvictionCandidate {
                id: "idle".into(),
                last_activity_ms: now - 4_000_000,
                rss_bytes: gb,
                eligible: true,
                keep_alive: false,
            },
        ];
        let plan = plan_evictions(policy, total_ram, now, &candidates);
        assert_eq!(plan, vec![("idle".to_string(), "idle_timeout")]);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn samples_real_system_memory_and_current_process_rss() {
        let total = system_total_memory_bytes();
        assert!(total > 64 * 1024 * 1024, "expected real system RAM, got {total}");
        let pid = std::process::id();
        let sampled = sample_process_tree_rss_bytes(&[pid]);
        assert!(
            sampled.get(&pid).copied().unwrap_or(0) > 0,
            "expected positive RSS for current test process"
        );
    }
}

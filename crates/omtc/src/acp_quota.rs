use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use omt_common::acp_agents::{AcpQuotaProbe, BuiltinAcpAgent};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const CACHE_TTL: Duration = Duration::from_secs(60);
const FORCE_MIN_INTERVAL: Duration = Duration::from_secs(12);
const HTTP_TIMEOUT: Duration = Duration::from_secs(8);
const CLI_TIMEOUT: Duration = Duration::from_secs(12);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct QuotaWindow {
    pub window: String,
    pub window_minutes: u32,
    pub remaining_pct: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resets_at_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct QuotaGroup {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub models_hint: Option<String>,
    pub windows: Vec<QuotaWindow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct BankedReset {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reset_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub display_label: String,
    pub remaining_count: u32,
    #[serde(default)]
    pub claimable: bool,
    #[serde(default)]
    pub direct_consume: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ineligible_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expire_time: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expire_time_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bucket_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct BankedResetConsumeOutcome {
    pub ok: bool,
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SubscriptionQuota {
    pub agent_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    pub updated_at_ms: u64,
    pub groups: Vec<QuotaGroup>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub banked_resets: Vec<BankedReset>,
}

struct CachedQuota {
    fetched_at: Instant,
    quota: Option<SubscriptionQuota>,
}

static QUOTA_CACHE: OnceLock<tokio::sync::Mutex<HashMap<String, CachedQuota>>> = OnceLock::new();

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

fn classify_window_minutes(minutes: u32) -> &'static str {
    if minutes <= 360 {
        "5h"
    } else if minutes <= 1_500 {
        "daily"
    } else if minutes <= 10_800 {
        "weekly"
    } else {
        "monthly"
    }
}

fn window_name_to_minutes(name: &str) -> (String, u32) {
    let lower = name.trim().to_ascii_lowercase();
    match lower.as_str() {
        "5h" | "five_hour" | "five-hour" | "5_hour" => ("5h".into(), 300),
        "daily" | "1d" | "day" => ("daily".into(), 1_440),
        "weekly" | "7d" | "seven_day" | "week" => ("weekly".into(), 10_080),
        "monthly" | "30d" | "thirty_day" | "month" => ("monthly".into(), 43_200),
        other => (other.to_string(), 10_080),
    }
}

fn used_percent_to_remaining(used_pct: f64) -> u8 {
    (100.0 - used_pct.clamp(0.0, 100.0)).round() as u8
}

fn fraction_to_remaining(remaining_fraction: f64) -> u8 {
    (remaining_fraction.clamp(0.0, 1.0) * 100.0).round() as u8
}

fn sort_windows(windows: &mut [QuotaWindow]) {
    windows.sort_by_key(|w| w.window_minutes);
}

pub(crate) fn parse_antigravity_usage_json(raw: &str, ts_ms: u64) -> Option<SubscriptionQuota> {
    let doc: Value = serde_json::from_str(raw).ok()?;
    let groups_val = doc
        .pointer("/command/data/groups")
        .or_else(|| doc.pointer("/data/groups"))
        .or_else(|| doc.get("groups"))?
        .as_array()?;
    let mut groups = Vec::new();
    for g in groups_val {
        let name = g
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Default")
            .to_string();
        let models_hint = g
            .get("description")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let Some(buckets) = g.get("buckets").and_then(Value::as_array) else {
            continue;
        };
        let mut windows = Vec::new();
        for b in buckets {
            let Some(frac) = b.get("remaining_fraction").and_then(Value::as_f64) else {
                continue;
            };
            let raw_win = b.get("window").and_then(Value::as_str).unwrap_or("weekly");
            let (window, window_minutes) = window_name_to_minutes(raw_win);
            let resets_at = b
                .get("reset_time")
                .or_else(|| b.get("resets_at"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            windows.push(QuotaWindow {
                window,
                window_minutes,
                remaining_pct: fraction_to_remaining(frac),
                resets_at,
                resets_at_ms: None,
            });
        }
        if !windows.is_empty() {
            sort_windows(&mut windows);
            groups.push(QuotaGroup {
                name,
                models_hint,
                windows,
            });
        }
    }
    let mut banked_resets = Vec::new();
    if let Some(resets_val) = doc
        .pointer("/command/data/banked_resets")
        .or_else(|| doc.pointer("/command/data/bankedResets"))
        .or_else(|| doc.pointer("/data/banked_resets"))
        .or_else(|| doc.pointer("/data/bankedResets"))
        .or_else(|| doc.get("banked_resets"))
        .or_else(|| doc.get("bankedResets"))
        .and_then(Value::as_array)
    {
        for item in resets_val {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let str_field = |keys: &[&str]| -> Option<String> {
                keys.iter()
                    .find_map(|k| obj.get(*k).and_then(Value::as_str))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
            };
            let reset_id = str_field(&["reset_id", "resetId", "id"]).unwrap_or_default();
            let display_label =
                str_field(&["display_label", "displayLabel", "label", "name"]).unwrap_or_default();
            let ineligible_reason = str_field(&["ineligible_reason", "ineligibleReason", "reason"]);
            let expire_time =
                str_field(&["expire_time", "expireTime", "expires_at", "expiresAt"]);
            let count_raw = ["remaining_count", "remainingCount", "claimable_count", "claimableCount", "count"]
                .iter()
                .find_map(|k| obj.get(*k).and_then(Value::as_u64));
            let claimable_opt = ["claimable", "is_claimable", "isClaimable"]
                .iter()
                .find_map(|k| obj.get(*k).and_then(Value::as_bool));
            let remaining_count = count_raw
                .map(|n| n.min(u32::MAX as u64) as u32)
                .unwrap_or_else(|| if claimable_opt == Some(true) { 1 } else { 0 });
            let claimable =
                claimable_opt.unwrap_or(remaining_count > 0 && ineligible_reason.is_none());
            let bucket_ids = obj
                .get("bucket_ids")
                .or_else(|| obj.get("bucketIds"))
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            if remaining_count == 0 && display_label.is_empty() && reset_id.is_empty() {
                continue;
            }
            banked_resets.push(BankedReset {
                reset_id,
                display_label,
                remaining_count,
                claimable,
                direct_consume: false,
                ineligible_reason,
                expire_time,
                expire_time_ms: None,
                bucket_ids,
            });
        }
    }
    if groups.is_empty() && banked_resets.is_empty() {
        return None;
    }
    Some(SubscriptionQuota {
        agent_id: "antigravity".into(),
        plan: None,
        updated_at_ms: ts_ms,
        groups,
        banked_resets,
    })
}

pub(crate) fn parse_codex_wham_usage_json(raw: &str, ts_ms: u64) -> Option<SubscriptionQuota> {
    let doc: Value = serde_json::from_str(raw).ok()?;
    let plan = doc
        .get("plan_type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let rl = doc.get("rate_limit")?;
    let mut windows = Vec::new();
    for key in ["primary_window", "secondary_window"] {
        let Some(win) = rl.get(key).filter(|v| v.is_object()) else {
            continue;
        };
        let Some(used) = win.get("used_percent").and_then(Value::as_f64) else {
            continue;
        };
        let secs = win
            .get("limit_window_seconds")
            .and_then(Value::as_u64)
            .unwrap_or(604_800);
        let minutes = secs.div_ceil(60).clamp(1, u32::MAX as u64) as u32;
        let resets_at_ms = win
            .get("reset_at")
            .and_then(Value::as_u64)
            .map(|s| s.saturating_mul(1000))
            .or_else(|| {
                win.get("reset_after_seconds")
                    .and_then(Value::as_u64)
                    .map(|after| ts_ms.saturating_add(after.saturating_mul(1000)))
            });
        windows.push(QuotaWindow {
            window: classify_window_minutes(minutes).into(),
            window_minutes: minutes,
            remaining_pct: used_percent_to_remaining(used),
            resets_at: None,
            resets_at_ms,
        });
    }
    if windows.is_empty() {
        return None;
    }
    sort_windows(&mut windows);
    Some(SubscriptionQuota {
        agent_id: "codex".into(),
        plan,
        updated_at_ms: ts_ms,
        groups: vec![QuotaGroup {
            name: "Codex".into(),
            models_hint: None,
            windows,
        }],
        banked_resets: Vec::new(),
    })
}

pub(crate) fn parse_codex_rollout_rate_limits(rl: &Value, ts_ms: u64) -> Option<SubscriptionQuota> {
    if !rl.is_object() {
        return None;
    }
    let plan = rl
        .get("plan_type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let mut windows = Vec::new();
    for key in ["primary", "secondary"] {
        let Some(win) = rl.get(key).filter(|v| v.is_object()) else {
            continue;
        };
        let Some(used) = win.get("used_percent").and_then(Value::as_f64) else {
            continue;
        };
        let minutes = win
            .get("window_minutes")
            .and_then(Value::as_u64)
            .unwrap_or(10_080)
            .clamp(1, u32::MAX as u64) as u32;
        let resets_at_ms = win
            .get("resets_at")
            .and_then(Value::as_u64)
            .map(|s| s.saturating_mul(1000));
        windows.push(QuotaWindow {
            window: classify_window_minutes(minutes).into(),
            window_minutes: minutes,
            remaining_pct: used_percent_to_remaining(used),
            resets_at: None,
            resets_at_ms,
        });
    }
    if windows.is_empty() {
        return None;
    }
    sort_windows(&mut windows);
    Some(SubscriptionQuota {
        agent_id: "codex".into(),
        plan,
        updated_at_ms: ts_ms,
        groups: vec![QuotaGroup {
            name: "Codex".into(),
            models_hint: None,
            windows,
        }],
        banked_resets: Vec::new(),
    })
}

pub(crate) fn parse_claude_oauth_usage_json(
    raw: &str,
    plan: Option<String>,
    ts_ms: u64,
) -> Option<SubscriptionQuota> {
    let doc: Value = serde_json::from_str(raw).ok()?;
    let mut main_windows = Vec::new();
    for (field, win_name, minutes) in [
        ("five_hour", "5h", 300u32),
        ("seven_day", "weekly", 10_080u32),
        ("monthly", "monthly", 43_200u32),
        ("thirty_day", "monthly", 43_200u32),
    ] {
        let Some(bucket) = doc.get(field).filter(|v| v.is_object()) else {
            continue;
        };
        let Some(util) = bucket.get("utilization").and_then(Value::as_f64) else {
            continue;
        };
        let resets_at = bucket
            .get("resets_at")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        main_windows.push(QuotaWindow {
            window: win_name.into(),
            window_minutes: minutes,
            remaining_pct: used_percent_to_remaining(util),
            resets_at,
            resets_at_ms: None,
        });
    }
    let mut groups = Vec::new();
    if !main_windows.is_empty() {
        sort_windows(&mut main_windows);
        groups.push(QuotaGroup {
            name: "Claude".into(),
            models_hint: None,
            windows: main_windows,
        });
    }
    for (field, group_name, hint) in [
        ("seven_day_sonnet", "Claude Sonnet", "Sonnet"),
        ("seven_day_opus", "Claude Opus", "Opus"),
    ] {
        let Some(bucket) = doc.get(field).filter(|v| v.is_object()) else {
            continue;
        };
        let Some(util) = bucket.get("utilization").and_then(Value::as_f64) else {
            continue;
        };
        let resets_at = bucket
            .get("resets_at")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        groups.push(QuotaGroup {
            name: group_name.into(),
            models_hint: Some(hint.into()),
            windows: vec![QuotaWindow {
                window: "weekly".into(),
                window_minutes: 10_080,
                remaining_pct: used_percent_to_remaining(util),
                resets_at,
                resets_at_ms: None,
            }],
        });
    }
    if groups.is_empty() {
        return None;
    }
    Some(SubscriptionQuota {
        agent_id: "claude".into(),
        plan,
        updated_at_ms: ts_ms,
        groups,
        banked_resets: Vec::new(),
    })
}

async fn probe_antigravity(agent_cmd: Option<&str>, ts_ms: u64) -> Option<SubscriptionQuota> {
    let resolved_fallback = crate::acp_registry::find_executable("agy");
    let bin: std::borrow::Cow<'_, str> = match agent_cmd.map(str::trim).filter(|s| !s.is_empty()) {
        Some(explicit) => std::borrow::Cow::Borrowed(explicit),
        None => match resolved_fallback {
            Some(path) => std::borrow::Cow::Owned(path.to_string_lossy().into_owned()),
            None => std::borrow::Cow::Borrowed("agy"),
        },
    };
    let mut cmd = tokio::process::Command::new(bin.as_ref());
    crate::agent_proxy::apply(cmd.as_std_mut(), "antigravity");
    let output = tokio::time::timeout(
        CLI_TIMEOUT,
        cmd
            .args(["usage", "--json"])
            .env("PATH", crate::acp_registry::effective_agent_path())
            .stdin(std::process::Stdio::null())
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    parse_antigravity_usage_json(text.trim(), ts_ms)
}

fn find_latest_codex_rollout_rate_limits(codex_home: &Path, ts_ms: u64) -> Option<SubscriptionQuota> {
    let sessions_dir = codex_home.join("sessions");
    let mut files: Vec<(SystemTime, PathBuf)> = Vec::new();
    let mut stack = vec![sessions_dir];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().and_then(|e| e.to_str()) == Some("jsonl")
                && let Ok(meta) = entry.metadata()
                && let Ok(mtime) = meta.modified()
            {
                files.push((mtime, path));
            }
        }
    }
    files.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, path) in files.into_iter().take(5) {
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        for line in content.lines().rev() {
            if !line.contains("rate_limits") {
                continue;
            }
            let Ok(val) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let rl = val
                .pointer("/payload/rate_limits")
                .or_else(|| val.get("rate_limits"));
            if let Some(rl) = rl
                && let Some(quota) = parse_codex_rollout_rate_limits(rl, ts_ms)
            {
                return Some(quota);
            }
        }
    }
    None
}

pub(crate) fn parse_codex_app_server_rate_limits(
    result: &Value,
    ts_ms: u64,
) -> Option<SubscriptionQuota> {
    let rl = result
        .get("rateLimits")
        .filter(|v| v.is_object())
        .or_else(|| result.pointer("/rateLimitsByLimitId/codex").filter(|v| v.is_object()));
    let plan = rl
        .and_then(|v| v.get("planType"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let mut windows = Vec::new();
    if let Some(rl_obj) = rl {
        for key in ["primary", "secondary"] {
            let Some(win) = rl_obj.get(key).filter(|v| v.is_object()) else {
                continue;
            };
            let Some(used) = win.get("usedPercent").and_then(Value::as_f64) else {
                continue;
            };
            let minutes = win
                .get("windowDurationMins")
                .and_then(Value::as_u64)
                .unwrap_or(10_080)
                .clamp(1, u32::MAX as u64) as u32;
            let resets_at_ms = win
                .get("resetsAt")
                .and_then(Value::as_u64)
                .map(|s| s.saturating_mul(1000));
            windows.push(QuotaWindow {
                window: classify_window_minutes(minutes).into(),
                window_minutes: minutes,
                remaining_pct: used_percent_to_remaining(used),
                resets_at: None,
                resets_at_ms,
            });
        }
    }

    let mut banked_resets = Vec::new();
    if let Some(rc) = result.get("rateLimitResetCredits").filter(|v| v.is_object()) {
        let avail_count = rc
            .get("availableCount")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .min(u32::MAX as u64) as u32;
        if let Some(credits) = rc.get("credits").and_then(Value::as_array) {
            for item in credits {
                let status = item
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                if !status.is_empty() && !status.eq_ignore_ascii_case("available") {
                    continue;
                }
                let reset_id = item
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let display_label = item
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Rate Limit Reset")
                    .to_string();
                let expire_time_ms = item
                    .get("expiresAt")
                    .and_then(Value::as_u64)
                    .map(|s| s.saturating_mul(1000));
                banked_resets.push(BankedReset {
                    reset_id,
                    display_label,
                    remaining_count: 1,
                    claimable: true,
                    direct_consume: true,
                    ineligible_reason: None,
                    expire_time: None,
                    expire_time_ms,
                    bucket_ids: Vec::new(),
                });
            }
            // If backend capped the detail rows below availableCount, reflect the extra count.
            let detailed_count = banked_resets.len() as u32;
            if avail_count > detailed_count {
                banked_resets.push(BankedReset {
                    reset_id: String::new(),
                    display_label: "Rate Limit Reset".into(),
                    remaining_count: avail_count - detailed_count,
                    claimable: true,
                    direct_consume: true,
                    ineligible_reason: None,
                    expire_time: None,
                    expire_time_ms: None,
                    bucket_ids: Vec::new(),
                });
            }
        } else if avail_count > 0 {
            banked_resets.push(BankedReset {
                reset_id: String::new(),
                display_label: "Rate Limit Reset".into(),
                remaining_count: avail_count,
                claimable: true,
                direct_consume: true,
                ineligible_reason: None,
                expire_time: None,
                expire_time_ms: None,
                bucket_ids: Vec::new(),
            });
        }
    }

    if windows.is_empty() && banked_resets.is_empty() {
        return None;
    }
    sort_windows(&mut windows);
    let groups = if windows.is_empty() {
        Vec::new()
    } else {
        vec![QuotaGroup {
            name: "Codex".into(),
            models_hint: None,
            windows,
        }]
    };
    Some(SubscriptionQuota {
        agent_id: "codex".into(),
        plan,
        updated_at_ms: ts_ms,
        groups,
        banked_resets,
    })
}

fn generate_uuid_v4() -> String {
    let hex = omt_common::crypto::random_hex(16);
    let mut b = [0u8; 16];
    if let Ok(decoded) = hex::decode(&hex)
        && decoded.len() == 16
    {
        b.copy_from_slice(&decoded);
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

async fn run_codex_app_server_rpc(method: &str, params: Value) -> Result<Value, String> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let mut cmd = tokio::process::Command::new("codex");
    crate::agent_proxy::apply(cmd.as_std_mut(), "codex");
    cmd.arg("app-server")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to start codex app-server: {e}"))?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "codex app-server stdin unavailable".to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "codex app-server stdout unavailable".to_string())?;
    let mut lines = BufReader::new(stdout).lines();

    let rpc_fut = async {
        let init_req = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "clientInfo": {
                    "name": "oh-my-term",
                    "version": omt_common::version::CLIENT,
                }
            }
        });
        stdin
            .write_all(format!("{init_req}\n").as_bytes())
            .await
            .map_err(|e| format!("write initialize: {e}"))?;
        stdin.flush().await.map_err(|e| format!("flush initialize: {e}"))?;

        let mut init_ok = false;
        while let Ok(Some(line)) = lines.next_line().await {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(msg) = serde_json::from_str::<Value>(trimmed)
                && msg.get("id").and_then(Value::as_i64) == Some(1)
            {
                if let Some(err) = msg.get("error") {
                    return Err(format!("codex app-server initialize error: {err}"));
                }
                init_ok = true;
                break;
            }
        }
        if !init_ok {
            return Err("codex app-server closed before initialize reply".into());
        }

        let initialized = serde_json::json!({ "jsonrpc": "2.0", "method": "initialized" });
        let req = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": method,
            "params": params,
        });
        stdin
            .write_all(format!("{initialized}\n{req}\n").as_bytes())
            .await
            .map_err(|e| format!("write {method}: {e}"))?;
        stdin.flush().await.map_err(|e| format!("flush {method}: {e}"))?;

        while let Ok(Some(line)) = lines.next_line().await {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(msg) = serde_json::from_str::<Value>(trimmed)
                && msg.get("id").and_then(Value::as_i64) == Some(2)
            {
                if let Some(err) = msg.get("error") {
                    let emsg = err
                        .get("message")
                        .and_then(Value::as_str)
                        .map(ToString::to_string)
                        .unwrap_or_else(|| err.to_string());
                    return Err(emsg);
                }
                return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
            }
        }
        Err(format!("codex app-server closed before {method} reply"))
    };

    let outcome = tokio::time::timeout(CLI_TIMEOUT, rpc_fut)
        .await
        .map_err(|_| format!("codex app-server {method} timed out"))
        .and_then(|r| r);
    let _ = child.kill().await;
    let _ = child.wait().await;
    outcome
}

async fn probe_codex(ts_ms: u64) -> Option<SubscriptionQuota> {
    if let Ok(result) = run_codex_app_server_rpc(
        "account/rateLimits/read",
        serde_json::json!({ "excludeResetCreditDetails": false }),
    )
    .await
        && let Some(quota) = parse_codex_app_server_rate_limits(&result, ts_ms)
    {
        return Some(quota);
    }

    let codex_home = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".codex")))?;
    let auth_path = codex_home.join("auth.json");
    if let Ok(raw) = tokio::fs::read_to_string(&auth_path).await
        && let Ok(doc) = serde_json::from_str::<Value>(&raw)
        && let Some(token) = doc.pointer("/tokens/access_token").and_then(Value::as_str)
        && !token.trim().is_empty()
    {
        let account_id = doc
            .pointer("/tokens/account_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Ok(client) = crate::agent_proxy::client("codex", reqwest::Client::builder().timeout(HTTP_TIMEOUT)) {
            let mut req = client
                .get("https://chatgpt.com/backend-api/wham/usage")
                .header("Authorization", format!("Bearer {}", token.trim()))
                .header("User-Agent", "codex-cli/1.0");
            if let Some(acct) = account_id {
                req = req.header("ChatGPT-Account-Id", acct);
            }
            if let Ok(resp) = req.send().await
                && resp.status().is_success()
                && let Ok(body) = resp.text().await
                && let Some(quota) = parse_codex_wham_usage_json(&body, ts_ms)
            {
                return Some(quota);
            }
        }
    }
    tokio::task::spawn_blocking(move || find_latest_codex_rollout_rate_limits(&codex_home, ts_ms))
        .await
        .ok()
        .flatten()
}

pub(crate) async fn consume_banked_reset(
    agent_id: &str,
    reset_id: Option<&str>,
) -> BankedResetConsumeOutcome {
    let Some(agent) = BuiltinAcpAgent::from_id(agent_id) else {
        return BankedResetConsumeOutcome {
            ok: false,
            outcome: "unsupported".into(),
            message: Some("Unsupported agent for direct banked reset redemption.".into()),
        };
    };
    if agent != BuiltinAcpAgent::Codex {
        return BankedResetConsumeOutcome {
            ok: false,
            outcome: "unsupported".into(),
            message: Some("Direct banked reset redemption is currently supported for Codex only.".into()),
        };
    }

    let mut params = serde_json::Map::new();
    params.insert("idempotencyKey".into(), Value::String(generate_uuid_v4()));
    if let Some(cid) = reset_id.map(str::trim).filter(|s| !s.is_empty()) {
        params.insert("creditId".into(), Value::String(cid.to_string()));
    }

    match run_codex_app_server_rpc("account/rateLimitResetCredit/consume", Value::Object(params))
        .await
    {
        Ok(res) => {
            let outcome = res
                .get("outcome")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .trim()
                .to_string();
            let ok = matches!(outcome.as_str(), "reset" | "alreadyRedeemed");
            if let Some(cache) = QUOTA_CACHE.get() {
                let mut guard = cache.lock().await;
                guard.remove("codex");
            }
            BankedResetConsumeOutcome {
                ok,
                outcome,
                message: None,
            }
        }
        Err(err) => BankedResetConsumeOutcome {
            ok: false,
            outcome: "error".into(),
            message: Some(err),
        },
    }
}

async fn read_claude_oauth_creds() -> Option<(String, Option<String>)> {
    let config_dir = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".claude")));
    let raw = if let Some(dir) = config_dir
        && let Ok(text) = tokio::fs::read_to_string(dir.join(".credentials.json")).await
    {
        Some(text)
    } else {
        #[cfg(target_os = "macos")]
        {
            tokio::time::timeout(
                Duration::from_secs(3),
                tokio::process::Command::new("security")
                    .args(["find-generic-password", "-s", "Claude Code-credentials", "-w"])
                    .stdin(std::process::Stdio::null())
                    .output(),
            )
            .await
            .ok()
            .and_then(Result::ok)
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        }
        #[cfg(not(target_os = "macos"))]
        {
            None
        }
    }?;
    let doc: Value = serde_json::from_str(&raw).ok()?;
    let oauth = doc.get("claudeAiOauth").unwrap_or(&doc);
    let token = oauth
        .get("accessToken")
        .and_then(Value::as_str)?
        .trim()
        .to_string();
    if token.is_empty() {
        return None;
    }
    let plan = oauth
        .get("subscriptionType")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    Some((token, plan))
}

async fn probe_claude(ts_ms: u64) -> Option<SubscriptionQuota> {
    let (token, plan) = read_claude_oauth_creds().await?;
    let client = crate::agent_proxy::client("claude", reqwest::Client::builder().timeout(HTTP_TIMEOUT)).ok()?;
    let resp = client
        .get("https://api.anthropic.com/api/oauth/usage")
        .header("Authorization", format!("Bearer {token}"))
        .header("anthropic-beta", "oauth-2025-04-20")
        .header("User-Agent", "claude-code/2.0")
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body = resp.text().await.ok()?;
    parse_claude_oauth_usage_json(&body, plan, ts_ms)
}

pub(crate) async fn fetch_subscription_quota(
    agent_id: &str,
    agent_cmd: Option<&str>,
    force: bool,
) -> Option<SubscriptionQuota> {
    let probe = BuiltinAcpAgent::from_id(agent_id)?.spec().quota_probe;
    if probe == AcpQuotaProbe::None {
        return None;
    }
    let cache_key = BuiltinAcpAgent::from_id(agent_id)?.id().to_string();
    let cache = QUOTA_CACHE.get_or_init(|| tokio::sync::Mutex::new(HashMap::new()));
    {
        let guard = cache.lock().await;
        if let Some(entry) = guard.get(&cache_key) {
            let age = entry.fetched_at.elapsed();
            let ttl = if force { FORCE_MIN_INTERVAL } else { CACHE_TTL };
            if age < ttl {
                return entry.quota.clone();
            }
        }
    }

    let ts_ms = now_ms();
    let fresh = match probe {
        AcpQuotaProbe::Antigravity => probe_antigravity(agent_cmd, ts_ms).await,
        AcpQuotaProbe::Codex => probe_codex(ts_ms).await,
        AcpQuotaProbe::Claude => probe_claude(ts_ms).await,
        AcpQuotaProbe::None => None,
    };

    let mut guard = cache.lock().await;
    // Preserve last known good quota on transient network failure if not expired for long.
    let result = match (&fresh, guard.get(&cache_key)) {
        (Some(q), _) => Some(q.clone()),
        (None, Some(prev)) if prev.quota.is_some() => prev.quota.clone(),
        _ => None,
    };
    guard.insert(
        cache_key,
        CachedQuota {
            fetched_at: Instant::now(),
            quota: result.clone(),
        },
    );
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_antigravity_usage_json_with_sorted_windows() {
        let raw = r#"{
            "status":"SUCCESS",
            "command":{
                "name":"usage",
                "data":{
                    "groups":[
                        {
                            "name":"Gemini Models",
                            "description":"Models within this group: Gemini 4 Neon, Gemini 4 Carbon",
                            "buckets":[
                                {"id":"gemini-weekly","window":"weekly","remaining_fraction":0.1275,"reset_time":"2026-12-14T05:53:21Z"},
                                {"id":"gemini-5h","window":"5h","remaining_fraction":0.9464,"reset_time":"2026-12-13T22:21:55Z"}
                            ]
                        }
                    ]
                }
            }
        }"#;
        let q = parse_antigravity_usage_json(raw, 1_700_000_000_000).unwrap();
        assert_eq!(q.agent_id, "antigravity");
        assert_eq!(q.groups.len(), 1);
        assert_eq!(q.groups[0].windows.len(), 2);
        assert_eq!(q.groups[0].windows[0].window, "5h");
        assert_eq!(q.groups[0].windows[0].remaining_pct, 95);
        assert_eq!(q.groups[0].windows[1].window, "weekly");
        assert_eq!(q.groups[0].windows[1].remaining_pct, 13);
        assert!(q.banked_resets.is_empty());
    }

    #[test]
    fn parses_antigravity_banked_resets() {
        let raw = r#"{
            "status":"SUCCESS",
            "command":{
                "name":"usage",
                "data":{
                    "groups":[
                        {
                            "name":"Gemini Models",
                            "buckets":[
                                {"id":"gemini-weekly","window":"weekly","remaining_fraction":0.05,"reset_time":"2026-12-14T05:53:21Z"}
                            ]
                        }
                    ],
                    "banked_resets":[
                        {
                            "reset_id":"rst-weekly-1",
                            "display_label":"Weekly Reset",
                            "remaining_count":2,
                            "claimable":true,
                            "expire_time":"2026-12-31T23:59:59Z",
                            "bucket_ids":["gemini-weekly"]
                        }
                    ]
                }
            }
        }"#;
        let q = parse_antigravity_usage_json(raw, 1_700_000_000_000).unwrap();
        assert_eq!(q.banked_resets.len(), 1);
        assert_eq!(q.banked_resets[0].reset_id, "rst-weekly-1");
        assert_eq!(q.banked_resets[0].display_label, "Weekly Reset");
        assert_eq!(q.banked_resets[0].remaining_count, 2);
        assert!(q.banked_resets[0].claimable);
        assert_eq!(
            q.banked_resets[0].expire_time.as_deref(),
            Some("2026-12-31T23:59:59Z")
        );
        assert_eq!(q.banked_resets[0].bucket_ids, vec!["gemini-weekly"]);
    }

    #[test]
    fn parses_codex_wham_and_rollout_remaining_percent() {
        let wham = r#"{
            "plan_type": "pro",
            "rate_limit": {
                "primary_window": {
                    "used_percent": 30,
                    "limit_window_seconds": 604800,
                    "reset_at": 1797695151
                },
                "secondary_window": null
            }
        }"#;
        let q = parse_codex_wham_usage_json(wham, 1_700_000_000_000).unwrap();
        assert_eq!(q.plan.as_deref(), Some("pro"));
        assert_eq!(q.groups[0].windows.len(), 1);
        assert_eq!(q.groups[0].windows[0].window, "weekly");
        assert_eq!(q.groups[0].windows[0].remaining_pct, 70);
        assert_eq!(q.groups[0].windows[0].resets_at_ms, Some(1_797_695_151_000));

        let rollout: Value = serde_json::json!({
            "plan_type": "plus",
            "primary": { "used_percent": 25.0, "window_minutes": 300, "resets_at": 1797600000 },
            "secondary": { "used_percent": 10.0, "window_minutes": 10080, "resets_at": 1797695151 }
        });
        let q2 = parse_codex_rollout_rate_limits(&rollout, 1_700_000_000_000).unwrap();
        assert_eq!(q2.groups[0].windows[0].window, "5h");
        assert_eq!(q2.groups[0].windows[0].remaining_pct, 75);
        assert_eq!(q2.groups[0].windows[1].window, "weekly");
        assert_eq!(q2.groups[0].windows[1].remaining_pct, 90);
    }

    #[test]
    fn parses_claude_oauth_usage_json_with_remaining_percent() {
        let raw = r#"{
            "five_hour": { "utilization": 42.0, "resets_at": "2026-12-14T06:00:00Z" },
            "seven_day": { "utilization": 18.0, "resets_at": "2026-12-18T00:00:00Z" },
            "seven_day_opus": { "utilization": 5.0, "resets_at": "2026-12-18T00:00:00Z" }
        }"#;
        let q = parse_claude_oauth_usage_json(raw, Some("max".into()), 1_700_000_000_000).unwrap();
        assert_eq!(q.plan.as_deref(), Some("max"));
        assert_eq!(q.groups[0].windows[0].window, "5h");
        assert_eq!(q.groups[0].windows[0].remaining_pct, 58);
        assert_eq!(q.groups[0].windows[1].window, "weekly");
        assert_eq!(q.groups[0].windows[1].remaining_pct, 82);
        assert_eq!(q.groups.len(), 2);
        assert_eq!(q.groups[1].name, "Claude Opus");
        assert_eq!(q.groups[1].windows[0].remaining_pct, 95);
    }

    #[test]
    fn parses_codex_app_server_rate_limits_and_banked_resets() {
        let resp: Value = serde_json::json!({
            "ordinaryUsageAllowed": true,
            "rateLimits": {
                "planType": "pro",
                "primary": { "usedPercent": 32, "windowDurationMins": 10080, "resetsAt": 1797695151 },
                "secondary": null
            },
            "rateLimitResetCredits": {
                "availableCount": 2,
                "credits": [
                    {
                        "id": "RateLimitResetCredit_abc",
                        "resetType": "codexRateLimits",
                        "status": "available",
                        "grantedAt": 1795672210,
                        "expiresAt": 1798264210,
                        "title": "Full reset"
                    }
                ]
            }
        });
        let q = parse_codex_app_server_rate_limits(&resp, 1_700_000_000_000).unwrap();
        assert_eq!(q.agent_id, "codex");
        assert_eq!(q.plan.as_deref(), Some("pro"));
        assert_eq!(q.groups[0].windows[0].window, "weekly");
        assert_eq!(q.groups[0].windows[0].remaining_pct, 68);
        assert_eq!(q.banked_resets.len(), 2);
        assert_eq!(q.banked_resets[0].reset_id, "RateLimitResetCredit_abc");
        assert_eq!(q.banked_resets[0].display_label, "Full reset");
        assert_eq!(q.banked_resets[0].remaining_count, 1);
        assert!(q.banked_resets[0].claimable);
        assert!(q.banked_resets[0].direct_consume);
        assert_eq!(q.banked_resets[0].expire_time_ms, Some(1_798_264_210_000));
        // Second entry accounts for availableCount(2) - detailed(1) = 1 extra credit.
        assert_eq!(q.banked_resets[1].remaining_count, 1);
        assert!(q.banked_resets[1].direct_consume);
    }
}

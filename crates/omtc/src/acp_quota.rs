use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use omt_common::acp_agents::{AcpQuotaProbe, BuiltinAcpAgent};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const CACHE_TTL: Duration = Duration::from_secs(60);
const FORCE_MIN_INTERVAL: Duration = Duration::from_secs(12);
const CLI_TIMEOUT: Duration = Duration::from_secs(12);
const CLAUDE_PTY_MIN_REFRESH_AGE_MS: u64 = 60_000;
const CLAUDE_PTY_TIMEOUT: Duration = Duration::from_secs(18);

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
static CLAUDE_PTY_REFRESH_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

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

fn parse_claude_cedar_ember(ce: &Value) -> Vec<BankedReset> {
    let eligible = ce.get("eligible").and_then(Value::as_bool).unwrap_or(true);
    let top_reason = ce
        .get("ineligible_reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let Some(grants) = ce.get("grants").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut banked_resets = Vec::new();
    for g in grants {
        let Some(obj) = g.as_object() else {
            continue;
        };
        let reset_id = obj
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("")
            .to_string();
        if reset_id.is_empty() {
            continue;
        }
        let remaining_count = obj
            .get("resets_left")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .min(u32::MAX as u64) as u32;
        if remaining_count == 0 {
            continue;
        }
        let display_label = obj
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Limit Reset")
            .to_string();
        let expire_time = obj
            .get("ends_at")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let bucket_ids = obj
            .get("clears")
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
        let paused = obj.get("paused").and_then(Value::as_bool).unwrap_or(false);
        let usable_now = obj.get("usable_now").and_then(Value::as_bool);
        let use_requires_limit = obj
            .get("use_requires_limit")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let unavailable_reason = obj
            .get("unavailable_reason")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let blocking: Vec<String> = obj
            .get("blocking")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();

        let (claimable, ineligible_reason) = if !eligible {
            (false, top_reason.clone().or(unavailable_reason))
        } else if paused {
            (false, Some("paused".into()))
        } else if usable_now == Some(false) {
            let reason = unavailable_reason
                .or_else(|| {
                    if !blocking.is_empty() {
                        Some(format!("blocked: {}", blocking.join(", ")))
                    } else {
                        None
                    }
                })
                .or_else(|| {
                    if use_requires_limit {
                        Some("not_limited".into())
                    } else {
                        None
                    }
                });
            (false, reason)
        } else {
            (true, None)
        };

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
    banked_resets
}

fn infer_claude_plan_from_usage(doc: &Value) -> Option<String> {
    let tier = doc
        .pointer("/cedar_ember/event_props/tier")
        .and_then(Value::as_str)?
        .trim()
        .to_ascii_lowercase();
    if tier.starts_with("claude_max") {
        Some("max".into())
    } else if tier.starts_with("claude_pro") {
        Some("pro".into())
    } else if tier.starts_with("claude_team") {
        Some("team".into())
    } else if tier.starts_with("claude_enterprise") {
        Some("enterprise".into())
    } else {
        None
    }
}

pub(crate) fn parse_claude_usage_value(
    doc: &Value,
    plan: Option<String>,
    ts_ms: u64,
) -> Option<SubscriptionQuota> {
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
    let banked_resets = doc
        .get("cedar_ember")
        .filter(|v| v.is_object())
        .map(parse_claude_cedar_ember)
        .unwrap_or_default();
    if groups.is_empty() && banked_resets.is_empty() {
        return None;
    }
    Some(SubscriptionQuota {
        agent_id: "claude".into(),
        plan: plan.or_else(|| infer_claude_plan_from_usage(doc)),
        updated_at_ms: ts_ms,
        groups,
        banked_resets,
    })
}

#[cfg(test)]
pub(crate) fn parse_claude_oauth_usage_json(
    raw: &str,
    plan: Option<String>,
    ts_ms: u64,
) -> Option<SubscriptionQuota> {
    let doc: Value = serde_json::from_str(raw).ok()?;
    parse_claude_usage_value(&doc, plan, ts_ms)
}

pub(crate) fn parse_claude_cached_usage_json(
    raw: &str,
    plan_hint: Option<String>,
    fallback_ts_ms: u64,
) -> Option<(u64, SubscriptionQuota)> {
    let doc: Value = serde_json::from_str(raw).ok()?;
    let cached = doc.get("cachedUsageUtilization")?.as_object()?;
    let fetched_at_ms = cached
        .get("fetchedAtMs")
        .and_then(Value::as_u64)
        .unwrap_or(fallback_ts_ms);
    let util = cached.get("utilization")?.as_object()?;
    let quota = parse_claude_usage_value(&Value::Object(util.clone()), plan_hint, fetched_at_ms)?;
    Some((fetched_at_ms, quota))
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
                    "version": omt_common::version::CLIENT_BUILD,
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
            message: Some(
                "Direct banked reset redemption is supported for Codex only.".into(),
            ),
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

fn claude_state_json_path() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from) {
        let p = dir.join(".claude.json");
        if p.exists() {
            return Some(p);
        }
    }
    home_dir().map(|h| h.join(".claude.json"))
}

fn read_claude_plan_hint() -> Option<String> {
    let config_dir = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".claude")))?;
    let raw = std::fs::read_to_string(config_dir.join(".credentials.json")).ok()?;
    let doc: Value = serde_json::from_str(&raw).ok()?;
    let oauth = doc.get("claudeAiOauth").unwrap_or(&doc);
    oauth
        .get("subscriptionType")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn read_claude_cached_usage_from(path: &Path, plan_hint: Option<String>, fallback_ts: u64) -> Option<(u64, SubscriptionQuota)> {
    let raw = std::fs::read_to_string(path).ok()?;
    parse_claude_cached_usage_json(&raw, plan_hint, fallback_ts)
}

fn pick_trusted_claude_cwd(claude_json_path: &Path, session_cwd: Option<&str>) -> Option<PathBuf> {
    let mut trusted: Vec<PathBuf> = Vec::new();
    if let Ok(raw) = std::fs::read_to_string(claude_json_path)
        && let Ok(doc) = serde_json::from_str::<Value>(&raw)
        && let Some(projects) = doc.get("projects").and_then(Value::as_object)
    {
        for (dir, meta) in projects {
            if meta
                .get("hasTrustDialogAccepted")
                .and_then(Value::as_bool)
                == Some(true)
            {
                let p = PathBuf::from(dir);
                if p.is_dir() {
                    trusted.push(p);
                }
            }
        }
    }
    if let Some(cwd) = session_cwd.map(str::trim).filter(|s| !s.is_empty()) {
        let p = PathBuf::from(cwd);
        if trusted.iter().any(|t| t == &p) {
            return Some(p);
        }
    }
    if let Some(first) = trusted.into_iter().next() {
        return Some(first);
    }
    session_cwd
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .or_else(home_dir)
}

#[cfg(unix)]
fn refresh_claude_usage_via_pty_with(
    claude_bin: &Path,
    claude_json_path: &Path,
    work_dir: &Path,
    before_fetched_at_ms: Option<u64>,
) -> bool {
    use std::io::Write;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;

    let mut master_fd: libc::c_int = -1;
    let mut slave_fd: libc::c_int = -1;
    let mut ws = libc::winsize {
        ws_row: 30,
        ws_col: 120,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let rc = unsafe {
        libc::openpty(
            &mut master_fd,
            &mut slave_fd,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut ws,
        )
    };
    if rc != 0 || master_fd < 0 || slave_fd < 0 {
        return false;
    }
    let master = unsafe { OwnedFd::from_raw_fd(master_fd) };
    let slave = unsafe { OwnedFd::from_raw_fd(slave_fd) };
    unsafe {
        let flags = libc::fcntl(master.as_raw_fd(), libc::F_GETFL);
        if flags >= 0 {
            libc::fcntl(master.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }

    let stdin_fd = unsafe { libc::dup(slave.as_raw_fd()) };
    let stdout_fd = unsafe { libc::dup(slave.as_raw_fd()) };
    let stderr_fd = unsafe { libc::dup(slave.as_raw_fd()) };
    if stdin_fd < 0 || stdout_fd < 0 || stderr_fd < 0 {
        for fd in [stdin_fd, stdout_fd, stderr_fd] {
            if fd >= 0 {
                unsafe { libc::close(fd) };
            }
        }
        return false;
    }

    let mut cmd = std::process::Command::new(claude_bin);
    crate::agent_proxy::apply(&mut cmd, "claude");
    cmd.current_dir(work_dir)
        .env("PATH", crate::acp_registry::effective_agent_path())
        .env("TERM", "xterm-256color")
        .stdin(unsafe { std::process::Stdio::from_raw_fd(stdin_fd) })
        .stdout(unsafe { std::process::Stdio::from_raw_fd(stdout_fd) })
        .stderr(unsafe { std::process::Stdio::from_raw_fd(stderr_fd) });

    let slave_raw = slave.as_raw_fd();
    unsafe {
        cmd.pre_exec(move || {
            libc::signal(libc::SIGCHLD, libc::SIG_DFL);
            libc::setsid();
            let _ = libc::ioctl(slave_raw, libc::TIOCSCTTY as _, 0);
            Ok(())
        });
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(_) => return false,
    };
    drop(slave);

    let mut master_file = std::fs::File::from(master);
    let mut output_buf: Vec<u8> = Vec::new();

    let drain_pty = |file: &mut std::fs::File, buf: &mut Vec<u8>, wait_ms: i32| {
        let mut pfd = libc::pollfd {
            fd: file.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut pfd, 1, wait_ms) };
        if ready > 0 && (pfd.revents & libc::POLLIN) != 0 {
            let mut tmp = [0u8; 4096];
            loop {
                let n = unsafe {
                    libc::read(
                        file.as_raw_fd(),
                        tmp.as_mut_ptr() as *mut libc::c_void,
                        tmp.len(),
                    )
                };
                if n > 0 {
                    buf.extend_from_slice(&tmp[..n as usize]);
                    if buf.len() > 65_536 {
                        let excess = buf.len() - 32_768;
                        buf.drain(..excess);
                    }
                } else {
                    break;
                }
            }
        }
    };

    let started = Instant::now();
    let boot_deadline = started + Duration::from_secs(4);
    let mut trust_prompt_seen = false;
    while Instant::now() < boot_deadline {
        if let Ok(Some(_)) = child.try_wait() {
            return false;
        }
        drain_pty(&mut master_file, &mut output_buf, 150);
        let text = String::from_utf8_lossy(&output_buf);
        if text.contains("Trust this folder?") {
            trust_prompt_seen = true;
            break;
        }
        // Prompt ready heuristic (once CLI has drawn prompt bar or ready marker).
        if Instant::now().duration_since(started) >= Duration::from_millis(1200)
            && (text.contains('\u{276f}') || text.contains("Claude Code") || text.contains("READY"))
        {
            break;
        }
    }

    let mut updated = false;
    if !trust_prompt_seen && child.try_wait().ok().flatten().is_none() {
        let _ = master_file.write_all(b"/usage");
        let _ = master_file.flush();
        let send_pause = Instant::now() + Duration::from_millis(350);
        while Instant::now() < send_pause {
            drain_pty(&mut master_file, &mut output_buf, 100);
        }
        let _ = master_file.write_all(b"\r");
        let _ = master_file.flush();

        let total_deadline = started + CLAUDE_PTY_TIMEOUT;
        while Instant::now() < total_deadline {
            drain_pty(&mut master_file, &mut output_buf, 200);
            if let Ok(raw) = std::fs::read_to_string(claude_json_path)
                && let Ok(doc) = serde_json::from_str::<Value>(&raw)
                && let Some(ft) = doc
                    .pointer("/cachedUsageUtilization/fetchedAtMs")
                    .and_then(Value::as_u64)
                && before_fetched_at_ms.is_none_or(|prev| ft > prev)
            {
                updated = true;
                break;
            }
            if let Ok(Some(_)) = child.try_wait() {
                break;
            }
        }
    }

    let _ = master_file.write_all(b"\x1b");
    let _ = master_file.flush();
    drain_pty(&mut master_file, &mut output_buf, 150);
    let _ = master_file.write_all(b"/exit\r");
    let _ = master_file.flush();

    let exit_deadline = Instant::now() + Duration::from_millis(900);
    let mut exited = false;
    while Instant::now() < exit_deadline {
        if let Ok(Some(_)) = child.try_wait() {
            exited = true;
            break;
        }
        drain_pty(&mut master_file, &mut output_buf, 100);
    }
    if !exited {
        let _ = child.kill();
        let _ = child.wait();
    }
    updated
}

#[cfg(not(unix))]
fn refresh_claude_usage_via_pty_with(
    _claude_bin: &Path,
    _claude_json_path: &Path,
    _work_dir: &Path,
    _before_fetched_at_ms: Option<u64>,
) -> bool {
    false
}

async fn probe_claude(
    force: bool,
    session_cwd: Option<&str>,
    ts_ms: u64,
) -> Option<SubscriptionQuota> {
    let claude_json_path = claude_state_json_path()?;
    let plan_hint = read_claude_plan_hint();
    let cached = read_claude_cached_usage_from(&claude_json_path, plan_hint.clone(), ts_ms);

    let need_pty_refresh = match &cached {
        None => true,
        Some((fetched_at_ms, _)) => {
            force && ts_ms.saturating_sub(*fetched_at_ms) >= CLAUDE_PTY_MIN_REFRESH_AGE_MS
        }
    };

    if need_pty_refresh {
        let lock = CLAUDE_PTY_REFRESH_LOCK.get_or_init(|| tokio::sync::Mutex::new(()));
        let _guard = lock.lock().await;
        // Re-check cache after acquiring the single-flight lock in case another refresh just finished.
        let latest = read_claude_cached_usage_from(&claude_json_path, plan_hint.clone(), now_ms());
        let still_needed = match &latest {
            None => true,
            Some((fetched_at_ms, _)) => {
                force && now_ms().saturating_sub(*fetched_at_ms) >= CLAUDE_PTY_MIN_REFRESH_AGE_MS
            }
        };
        if still_needed
            && let Some(claude_bin) = crate::acp_registry::find_executable("claude")
            && let Some(work_dir) = pick_trusted_claude_cwd(&claude_json_path, session_cwd)
        {
            let before_ts = latest.as_ref().map(|(ft, _)| *ft);
            let cj_clone = claude_json_path.clone();
            let _ = tokio::task::spawn_blocking(move || {
                refresh_claude_usage_via_pty_with(&claude_bin, &cj_clone, &work_dir, before_ts)
            })
            .await;
        }
        return read_claude_cached_usage_from(&claude_json_path, plan_hint, now_ms())
            .map(|(_, q)| q)
            .or_else(|| cached.map(|(_, q)| q));
    }

    cached.map(|(_, q)| q)
}

pub(crate) fn parse_acp_quota_status(
    doc: &Value,
    agent_id: &str,
    plan_hint: Option<String>,
    ts_ms: u64,
) -> Option<SubscriptionQuota> {
    let pools = doc.get("pools")?.as_array()?;
    let mut groups = Vec::new();
    let agent_lower = agent_id.trim().to_ascii_lowercase();
    let default_group_name = match agent_lower.as_str() {
        "claude" => "Claude",
        "codex" => "Codex",
        "antigravity" => "Antigravity",
        other if !other.is_empty() => other,
        _ => "Default",
    };

    for pool in pools {
        let Some(pool_obj) = pool.as_object() else {
            continue;
        };
        let pool_id = pool_obj
            .get("poolId")
            .or_else(|| pool_obj.get("pool_id"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let pool_label = pool_obj
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(default_group_name);
        let Some(meters) = pool_obj.get("meters").and_then(Value::as_array) else {
            continue;
        };
        let mut windows = Vec::new();
        for meter in meters {
            let Some(meter_obj) = meter.as_object() else {
                continue;
            };
            let Some(used_pct) = meter_obj
                .get("usedPercent")
                .or_else(|| meter_obj.get("used_percent"))
                .and_then(Value::as_f64)
            else {
                continue;
            };
            let meter_id = meter_obj
                .get("meterId")
                .or_else(|| meter_obj.get("meter_id"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let raw_window = meter_obj
                .get("window")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let (win_name, win_minutes) = match (raw_window, meter_id) {
                ("PT5H", _) | (_, "five_hour") => ("5h".to_string(), 300u32),
                ("P1D", _) | (_, "daily") => ("daily".to_string(), 1_440u32),
                ("P7D", _) => ("weekly".to_string(), 10_080u32),
                ("P30D", _) | (_, "monthly_cap") | (_, "monthly") => ("monthly".to_string(), 43_200u32),
                (_, id) if id.starts_with("seven_day") => ("weekly".to_string(), 10_080u32),
                (w, _) if !w.is_empty() => window_name_to_minutes(w),
                (_, id) if !id.is_empty() => window_name_to_minutes(id),
                _ => ("weekly".to_string(), 10_080u32),
            };
            let resets_at = meter_obj
                .get("resetsAt")
                .or_else(|| meter_obj.get("resets_at"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            windows.push(QuotaWindow {
                window: win_name,
                window_minutes: win_minutes,
                remaining_pct: used_percent_to_remaining(used_pct),
                resets_at,
                resets_at_ms: None,
            });
        }
        if windows.is_empty() {
            continue;
        }
        sort_windows(&mut windows);
        let (group_name, models_hint) = if pool_id == "plan" {
            (default_group_name.to_string(), None)
        } else if pool_id.starts_with("seven_day_") {
            let model = pool_label
                .strip_suffix(" weekly")
                .or_else(|| pool_label.strip_suffix(" Weekly"))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(pool_label);
            let name = if default_group_name == "Claude" && !model.starts_with("Claude") {
                format!("Claude {model}")
            } else {
                model.to_string()
            };
            (name, Some(model.to_string()))
        } else {
            (pool_label.to_string(), None)
        };
        groups.push(QuotaGroup {
            name: group_name,
            models_hint,
            windows,
        });
    }
    if groups.is_empty() {
        return None;
    }
    Some(SubscriptionQuota {
        agent_id: agent_id.trim().to_ascii_lowercase(),
        plan: plan_hint,
        updated_at_ms: ts_ms,
        groups,
        banked_resets: Vec::new(),
    })
}

pub(crate) fn enrich_claude_acp_quota(quota: &mut SubscriptionQuota) {
    if !quota.agent_id.eq_ignore_ascii_case("claude") {
        return;
    }
    if quota.plan.is_none() {
        quota.plan = read_claude_plan_hint();
    }
    if let Some(claude_json_path) = claude_state_json_path()
        && let Some((_, cached)) =
            read_claude_cached_usage_from(&claude_json_path, quota.plan.clone(), quota.updated_at_ms)
    {
        if quota.plan.is_none() {
            quota.plan = cached.plan;
        }
        if quota.banked_resets.is_empty() && !cached.banked_resets.is_empty() {
            quota.banked_resets = cached.banked_resets;
        }
    }
}

pub(crate) async fn merge_cached_codex_banked_resets(quota: &mut SubscriptionQuota) {
    if !quota.agent_id.eq_ignore_ascii_case("codex") {
        return;
    }
    let Some(cache) = QUOTA_CACHE.get() else {
        return;
    };
    let guard = cache.lock().await;
    let Some(cached) = guard.get("codex").and_then(|e| e.quota.as_ref()) else {
        return;
    };
    if quota.plan.is_none() {
        quota.plan = cached.plan.clone();
    }
    if quota.banked_resets.is_empty() && !cached.banked_resets.is_empty() {
        quota.banked_resets = cached.banked_resets.clone();
    }
}

pub(crate) async fn fetch_subscription_quota(
    agent_id: &str,
    agent_cmd: Option<&str>,
    session_cwd: Option<&str>,
    force: bool,
) -> Option<SubscriptionQuota> {
    let probe = BuiltinAcpAgent::from_id(agent_id)?.spec().quota_probe;
    if probe == AcpQuotaProbe::None {
        return None;
    }
    if probe == AcpQuotaProbe::Claude {
        return probe_claude(force, session_cwd, now_ms()).await;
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
        AcpQuotaProbe::Claude | AcpQuotaProbe::None => None,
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
    fn parses_codex_rollout_remaining_percent() {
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
        assert!(q.banked_resets.is_empty());
    }

    #[test]
    fn parses_claude_cedar_ember_banked_resets() {
        let raw = r#"{
            "five_hour": { "utilization": 30.0, "resets_at": "2026-12-23T14:40:00+00:00" },
            "seven_day": { "utilization": 11.0, "resets_at": "2026-12-29T07:00:00+00:00" },
            "cedar_ember": {
                "eligible": true,
                "ineligible_reason": null,
                "at_limit": false,
                "exhausted": [],
                "grants": [
                    {
                        "id": "full-reset-2612",
                        "label": "One full limit reset (December 2026)",
                        "resets_total": 1,
                        "resets_left": 1,
                        "starts_at": "2026-12-21T19:00:00+00:00",
                        "ends_at": "2026-12-25T07:59:00+00:00",
                        "clears": ["five_hour", "seven_day"],
                        "paused": false,
                        "usable_now": true,
                        "use_requires_limit": false,
                        "blocking": [],
                        "unavailable_reason": null
                    },
                    {
                        "id": "wall-only-2612",
                        "label": "Limit-only reset",
                        "resets_total": 2,
                        "resets_left": 2,
                        "ends_at": "2026-12-31T00:00:00+00:00",
                        "clears": ["five_hour"],
                        "paused": false,
                        "usable_now": false,
                        "use_requires_limit": true,
                        "blocking": []
                    },
                    {
                        "id": "spent-2612",
                        "label": "Spent reset",
                        "resets_total": 1,
                        "resets_left": 0,
                        "usable_now": false
                    }
                ],
                "next_grant_id": "full-reset-2612"
            }
        }"#;
        let q = parse_claude_oauth_usage_json(raw, Some("max".into()), 1_700_000_000_000).unwrap();
        assert_eq!(q.agent_id, "claude");
        assert_eq!(q.banked_resets.len(), 2);
        assert_eq!(q.banked_resets[0].reset_id, "full-reset-2612");
        assert_eq!(
            q.banked_resets[0].display_label,
            "One full limit reset (December 2026)"
        );
        assert_eq!(q.banked_resets[0].remaining_count, 1);
        assert!(q.banked_resets[0].claimable);
        assert!(!q.banked_resets[0].direct_consume);
        assert_eq!(
            q.banked_resets[0].expire_time.as_deref(),
            Some("2026-12-25T07:59:00+00:00")
        );
        assert_eq!(q.banked_resets[0].bucket_ids, vec!["five_hour", "seven_day"]);

        assert_eq!(q.banked_resets[1].reset_id, "wall-only-2612");
        assert_eq!(q.banked_resets[1].remaining_count, 2);
        assert!(!q.banked_resets[1].claimable);
        assert!(!q.banked_resets[1].direct_consume);
        assert_eq!(
            q.banked_resets[1].ineligible_reason.as_deref(),
            Some("not_limited")
        );
    }

    #[test]
    fn parses_claude_cached_usage_json_with_fetched_at_and_inferred_plan() {
        let raw = r#"{
            "cachedUsageUtilization": {
                "fetchedAtMs": 1798025470256,
                "accountUuid": "acc-1",
                "utilization": {
                    "five_hour": { "utilization": 49.0, "resets_at": "2026-12-23T14:40:00+00:00" },
                    "seven_day": { "utilization": 13.0, "resets_at": "2026-12-29T07:00:00+00:00" },
                    "cedar_ember": {
                        "eligible": true,
                        "grants": [{
                            "id": "full-reset-2612",
                            "label": "One full limit reset (December 2026)",
                            "resets_left": 1,
                            "ends_at": "2026-12-25T07:59:00+00:00",
                            "clears": ["five_hour", "seven_day"],
                            "paused": false,
                            "usable_now": true
                        }],
                        "event_props": { "tier": "claude_max_5x" }
                    }
                }
            }
        }"#;
        let (fetched_at, q) = parse_claude_cached_usage_json(raw, None, 1_700_000_000_000).unwrap();
        assert_eq!(fetched_at, 1_798_025_470_256);
        assert_eq!(q.updated_at_ms, 1_798_025_470_256);
        assert_eq!(q.plan.as_deref(), Some("max"));
        assert_eq!(q.groups[0].windows[0].remaining_pct, 51);
        assert_eq!(q.groups[0].windows[1].remaining_pct, 87);
        assert_eq!(q.banked_resets.len(), 1);
        assert!(!q.banked_resets[0].direct_consume);
    }

    #[cfg(unix)]
    #[test]
    fn claude_pty_refresh_updates_cached_usage_and_banked_resets() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let claude_json = dir.path().join(".claude.json");
        let work_dir = dir.path().join("proj");
        std::fs::create_dir_all(&work_dir).unwrap();

        let initial_ts = 1_700_000_000_000u64;
        let refreshed_ts = 1_700_000_999_000u64;
        let initial_doc = serde_json::json!({
            "projects": {
                work_dir.to_string_lossy().to_string(): { "hasTrustDialogAccepted": true }
            },
            "cachedUsageUtilization": {
                "fetchedAtMs": initial_ts,
                "utilization": {
                    "five_hour": { "utilization": 80.0, "resets_at": "2026-12-23T14:40:00+00:00" }
                }
            }
        });
        std::fs::write(&claude_json, serde_json::to_string(&initial_doc).unwrap()).unwrap();

        let fake_claude = dir.path().join("fake-claude.sh");
        let script = format!(
            "#!/bin/sh\nprintf 'Claude Code ready\\n'\nwhile IFS= read -r line; do\n  case \"$line\" in\n    */usage*)\n      cat > '{}' << 'EOF'\n{{\n  \"cachedUsageUtilization\": {{\n    \"fetchedAtMs\": {},\n    \"utilization\": {{\n      \"five_hour\": {{ \"utilization\": 25.0, \"resets_at\": \"2026-12-23T14:40:00+00:00\" }},\n      \"seven_day\": {{ \"utilization\": 10.0, \"resets_at\": \"2026-12-29T07:00:00+00:00\" }},\n      \"cedar_ember\": {{\n        \"eligible\": true,\n        \"grants\": [{{\n          \"id\": \"full-reset-2612\",\n          \"label\": \"One full limit reset (December 2026)\",\n          \"resets_left\": 1,\n          \"ends_at\": \"2026-12-25T07:59:00+00:00\",\n          \"clears\": [\"five_hour\", \"seven_day\"],\n          \"paused\": false,\n          \"usable_now\": true\n        }}],\n        \"event_props\": {{ \"tier\": \"claude_max_5x\" }}\n      }}\n    }}\n  }}\n}}\nEOF\n      ;;\n    */exit*)\n      exit 0\n      ;;\n  esac\ndone\n",
            claude_json.display(),
            refreshed_ts
        );
        std::fs::write(&fake_claude, script).unwrap();
        std::fs::set_permissions(&fake_claude, std::fs::Permissions::from_mode(0o755)).unwrap();

        let picked = pick_trusted_claude_cwd(&claude_json, None).unwrap();
        assert_eq!(picked, work_dir);

        let updated = refresh_claude_usage_via_pty_with(
            &fake_claude,
            &claude_json,
            &picked,
            Some(initial_ts),
        );
        assert!(updated, "PTY refresh should detect updated fetchedAtMs");

        let (ft, q) = read_claude_cached_usage_from(&claude_json, None, 0).unwrap();
        assert_eq!(ft, refreshed_ts);
        assert_eq!(q.updated_at_ms, refreshed_ts);
        assert_eq!(q.plan.as_deref(), Some("max"));
        assert_eq!(q.groups[0].windows[0].remaining_pct, 75);
        assert_eq!(q.banked_resets.len(), 1);
        assert_eq!(q.banked_resets[0].reset_id, "full-reset-2612");
        assert!(!q.banked_resets[0].direct_consume);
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

    #[test]
    fn parses_acp_quota_status_pools_for_claude() {
        let doc = serde_json::json!({
            "pools": [
                {
                    "poolId": "plan",
                    "label": "Plan usage",
                    "state": "available",
                    "meters": [
                        {
                            "meterId": "five_hour",
                            "label": "5-hour limit",
                            "usedPercent": 23.4,
                            "window": "PT5H",
                            "resetsAt": "2026-12-29T16:00:00.000Z",
                            "status": "ok"
                        },
                        {
                            "meterId": "seven_day",
                            "label": "Weekly limit",
                            "usedPercent": 41.0,
                            "window": "P7D",
                            "resetsAt": "2027-01-03T00:00:00.000Z",
                            "status": "ok"
                        }
                    ]
                },
                {
                    "poolId": "seven_day_opus",
                    "label": "Opus weekly",
                    "state": "available",
                    "meters": [
                        {
                            "meterId": "seven_day",
                            "label": "Weekly limit",
                            "usedPercent": 60.0,
                            "window": "P7D",
                            "resetsAt": "2027-01-03T00:00:00.000Z"
                        }
                    ]
                },
                {
                    "poolId": "extra_usage",
                    "label": "Extra usage",
                    "state": "unavailable",
                    "meters": []
                }
            ]
        });
        let q = parse_acp_quota_status(&doc, "claude", Some("max".into()), 1_700_000_000_000)
            .expect("should parse pools");
        assert_eq!(q.agent_id, "claude");
        assert_eq!(q.plan.as_deref(), Some("max"));
        assert_eq!(q.groups.len(), 2);
        assert_eq!(q.groups[0].name, "Claude");
        assert_eq!(q.groups[0].windows.len(), 2);
        assert_eq!(q.groups[0].windows[0].window, "5h");
        assert_eq!(q.groups[0].windows[0].remaining_pct, 77);
        assert_eq!(
            q.groups[0].windows[0].resets_at.as_deref(),
            Some("2026-12-29T16:00:00.000Z")
        );
        assert_eq!(q.groups[0].windows[1].window, "weekly");
        assert_eq!(q.groups[0].windows[1].remaining_pct, 59);
        assert_eq!(q.groups[1].name, "Claude Opus");
        assert_eq!(q.groups[1].models_hint.as_deref(), Some("Opus"));
        assert_eq!(q.groups[1].windows[0].remaining_pct, 40);

        // Empty pools returns None so callers can fall back cleanly.
        assert!(parse_acp_quota_status(&serde_json::json!({ "pools": [] }), "claude", None, 1).is_none());
    }
}

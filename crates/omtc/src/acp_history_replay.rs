use fs2::FileExt;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CodexLockHolder {
    Unlocked,
    ManagedDaemon { pid: u32 },
    OtherProcess { pid: u32, cmdline: String },
    Unknown,
}

pub(crate) fn is_codex_active_writer_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("in use by another codex client")
        || lower.contains("already has an active writer")
        || lower.contains("thread_active_writer")
}

pub(crate) fn is_codex_model_provider_mismatch_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("model_provider_mismatch")
        || lower.contains("modelprovidermismatch")
        || lower.contains("cannot change this thread's model provider")
        || (lower.contains("uses model provider") && lower.contains("cannot continue on"))
}

pub(crate) fn codex_writer_lock_path(session_id: &str) -> Option<PathBuf> {
    let trimmed = session_id.trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || trimmed.contains('\0')
    {
        return None;
    }
    let codex_home = std::env::var_os("CODEX_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".codex")))?;
    Some(
        codex_home
            .join("thread-writer-locks")
            .join(format!("{trimmed}.lock")),
    )
}

pub(crate) fn is_writer_lock_free(lock_path: &Path) -> bool {
    if !lock_path.exists() {
        return true;
    }
    let Ok(file) = OpenOptions::new().read(true).write(true).open(lock_path) else {
        return false;
    };
    match file.try_lock_exclusive() {
        Ok(()) => {
            let _ = file.unlock();
            true
        }
        Err(_) => false,
    }
}

pub(crate) fn inspect_codex_lock_holder(lock_path: &Path) -> CodexLockHolder {
    if is_writer_lock_free(lock_path) {
        return CodexLockHolder::Unlocked;
    }
    inspect_lock_holder_os(lock_path)
}

pub(crate) async fn wait_for_codex_writer_lock_release(
    lock_path: &Path,
    max_wait: Duration,
    poll_interval: Duration,
    is_cancelled: impl Fn() -> bool,
) -> bool {
    let deadline = Instant::now() + max_wait;
    loop {
        if is_cancelled() {
            return false;
        }
        if is_writer_lock_free(lock_path) {
            return true;
        }
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        let sleep_for = poll_interval.min(deadline.saturating_duration_since(now));
        tokio::time::sleep(sleep_for).await;
    }
}

#[cfg(target_os = "linux")]
fn inspect_lock_holder_os(lock_path: &Path) -> CodexLockHolder {
    use std::os::unix::fs::MetadataExt;

    let Ok(meta) = std::fs::metadata(lock_path) else {
        return CodexLockHolder::Unknown;
    };
    let dev = meta.dev();
    let ino = meta.ino();
    // Linux /proc/locks formats device IDs as lower-case hex major:minor:ino.
    let major = libc::major(dev);
    let minor = libc::minor(dev);
    let target_id = format!("{major:02x}:{minor:02x}:{ino}");

    let Ok(locks) = std::fs::read_to_string("/proc/locks") else {
        return CodexLockHolder::Unknown;
    };
    let my_pid = std::process::id();
    for line in locks.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        // Format: "<idx>: FLOCK ADVISORY WRITE <pid> <maj:min:ino> <start> <end>"
        if cols.len() < 6 || cols[5] != target_id {
            continue;
        }
        let Ok(pid) = cols[4].parse::<u32>() else {
            continue;
        };
        if pid == my_pid {
            continue;
        }
        let cmdline = read_linux_cmdline(pid);
        if is_codex_managed_daemon_cmdline(&cmdline) {
            return CodexLockHolder::ManagedDaemon { pid };
        }
        return CodexLockHolder::OtherProcess { pid, cmdline };
    }
    CodexLockHolder::Unknown
}

#[cfg(not(target_os = "linux"))]
fn inspect_lock_holder_os(_lock_path: &Path) -> CodexLockHolder {
    CodexLockHolder::Unknown
}

#[cfg(target_os = "linux")]
fn read_linux_cmdline(pid: u32) -> String {
    let Ok(raw) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
        return String::new();
    };
    raw.split(|b| *b == 0)
        .filter(|part| !part.is_empty())
        .map(|part| String::from_utf8_lossy(part).into_owned())
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(any(target_os = "linux", test))]
fn is_codex_managed_daemon_cmdline(cmdline: &str) -> bool {
    cmdline.contains("codex") && cmdline.contains("--managed-daemon")
}

pub(crate) fn read_claude_session_replay_events(
    session_id: &str,
    cwd: &str,
    max_events: usize,
    max_text_bytes: usize,
) -> Vec<Value> {
    let Some(file_path) = find_claude_session_file(session_id, cwd) else {
        return Vec::new();
    };
    read_claude_jsonl_replay_events(&file_path, session_id, max_events, max_text_bytes)
}

pub(crate) fn read_claude_jsonl_replay_events(
    file_path: &Path,
    session_id: &str,
    max_events: usize,
    max_text_bytes: usize,
) -> Vec<Value> {
    let Ok(file) = File::open(file_path) else {
        return Vec::new();
    };
    let reader = BufReader::new(file);
    let mut events = Vec::new();
    let mut turn_seq: u64 = 0;
    let mut active_turn_id = String::new();

    for line_res in reader.lines() {
        let Ok(line) = line_res else {
            continue;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if entry.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        if let Some(entry_sid) = entry.get("sessionId").and_then(Value::as_str)
            && !entry_sid.is_empty()
            && entry_sid != session_id
        {
            continue;
        }
        let Some(entry_type) = entry.get("type").and_then(Value::as_str) else {
            continue;
        };
        if entry_type != "user" && entry_type != "assistant" {
            continue;
        }
        let Some(message) = entry.get("message") else {
            continue;
        };
        let role = message.get("role").and_then(Value::as_str).unwrap_or(entry_type);
        let Some(content) = message.get("content") else {
            continue;
        };

        let entry_ts = extract_timestamp_ms(entry.get("timestamp"));

        if role == "user" {
            extract_claude_user_events(
                content,
                entry_ts,
                &mut turn_seq,
                &mut active_turn_id,
                max_text_bytes,
                &mut events,
            );
        } else if role == "assistant" {
            extract_claude_assistant_events(
                content,
                entry_ts,
                &active_turn_id,
                max_text_bytes,
                &mut events,
            );
        }
    }

    if events.len() > max_events {
        events.drain(..events.len() - max_events);
    }
    events
}

fn extract_claude_user_events(
    content: &Value,
    entry_ts: Option<u64>,
    turn_seq: &mut u64,
    active_turn_id: &mut String,
    max_text_bytes: usize,
    out: &mut Vec<Value>,
) {
    if let Some(text) = content.as_str() {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        *turn_seq += 1;
        *active_turn_id = format!("replay-{turn_seq}");
        let mut ev = json!({
            "type": "user_message",
            "turn_id": active_turn_id,
            "text": truncate_utf8(trimmed, max_text_bytes),
            "replayed": true,
        });
        if let Some(ts) = entry_ts {
            stamp_replay_event_ts(&mut ev, ts);
        }
        out.push(ev);
        return;
    }

    let Some(blocks) = content.as_array() else {
        return;
    };
    let mut user_texts = Vec::new();
    for block in blocks {
        let btype = block.get("type").and_then(Value::as_str).unwrap_or("");
        match btype {
            "text" => {
                if let Some(t) = block.get("text").and_then(Value::as_str)
                    && !t.trim().is_empty()
                {
                    user_texts.push(t);
                }
            }
            "tool_result" => {
                let tool_id = block
                    .get("tool_use_id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if tool_id.is_empty() {
                    continue;
                }
                let is_err = block.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                let result_text = extract_tool_result_text(block.get("content"));
                let mut ev = json!({
                    "type": "tool_call_update",
                    "turn_id": active_turn_id,
                    "tool_call_id": tool_id,
                    "status": if is_err { "failed" } else { "completed" },
                    "content": if result_text.is_empty() {
                        Value::Null
                    } else {
                        json!(truncate_utf8(&result_text, max_text_bytes))
                    },
                    "replayed": true,
                });
                if let Some(ts) = entry_ts {
                    stamp_replay_event_ts(&mut ev, ts);
                }
                out.push(ev);
            }
            _ => {}
        }
    }
    if !user_texts.is_empty() {
        *turn_seq += 1;
        *active_turn_id = format!("replay-{turn_seq}");
        let joined = user_texts.join("\n");
        let mut ev = json!({
            "type": "user_message",
            "turn_id": active_turn_id,
            "text": truncate_utf8(&joined, max_text_bytes),
            "replayed": true,
        });
        if let Some(ts) = entry_ts {
            stamp_replay_event_ts(&mut ev, ts);
        }
        out.push(ev);
    }
}

fn extract_claude_assistant_events(
    content: &Value,
    entry_ts: Option<u64>,
    active_turn_id: &str,
    max_text_bytes: usize,
    out: &mut Vec<Value>,
) {
    if let Some(text) = content.as_str() {
        if !text.is_empty() {
            let mut ev = json!({
                "type": "agent_message_chunk",
                "turn_id": active_turn_id,
                "text": truncate_utf8(text, max_text_bytes),
                "replayed": true,
            });
            if let Some(ts) = entry_ts {
                stamp_replay_event_ts(&mut ev, ts);
            }
            out.push(ev);
        }
        return;
    }
    let Some(blocks) = content.as_array() else {
        return;
    };
    for block in blocks {
        let btype = block.get("type").and_then(Value::as_str).unwrap_or("");
        match btype {
            "text" => {
                if let Some(text) = block.get("text").and_then(Value::as_str)
                    && !text.is_empty()
                {
                    let mut ev = json!({
                        "type": "agent_message_chunk",
                        "turn_id": active_turn_id,
                        "text": truncate_utf8(text, max_text_bytes),
                        "replayed": true,
                    });
                    if let Some(ts) = entry_ts {
                        stamp_replay_event_ts(&mut ev, ts);
                    }
                    out.push(ev);
                }
            }
            "thinking" => {
                if let Some(text) = block.get("thinking").and_then(Value::as_str)
                    && !text.is_empty()
                {
                    let mut ev = json!({
                        "type": "agent_thought_chunk",
                        "turn_id": active_turn_id,
                        "text": truncate_utf8(text, max_text_bytes),
                        "replayed": true,
                    });
                    if let Some(ts) = entry_ts {
                        stamp_replay_event_ts(&mut ev, ts);
                    }
                    out.push(ev);
                }
            }
            "tool_use" => {
                let id = block.get("id").and_then(Value::as_str).unwrap_or("");
                let name = block.get("name").and_then(Value::as_str).unwrap_or("tool");
                if id.is_empty() {
                    continue;
                }
                let mut ev = json!({
                    "type": "tool_call",
                    "turn_id": active_turn_id,
                    "tool_call_id": id,
                    "title": name,
                    "kind": name.to_ascii_lowercase(),
                    "status": "completed",
                    "raw_input": block.get("input").cloned().unwrap_or(Value::Null),
                    "replayed": true,
                });
                if let Some(ts) = entry_ts {
                    stamp_replay_event_ts(&mut ev, ts);
                }
                out.push(ev);
            }
            _ => {}
        }
    }
}

fn extract_tool_result_text(content: Option<&Value>) -> String {
    let Some(val) = content else {
        return String::new();
    };
    if let Some(s) = val.as_str() {
        return s.to_string();
    }
    let Some(arr) = val.as_array() else {
        return String::new();
    };
    arr.iter()
        .filter_map(|item| {
            item.get("text")
                .and_then(Value::as_str)
                .or_else(|| item.as_str())
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn find_claude_session_file(session_id: &str, cwd: &str) -> Option<PathBuf> {
    let trimmed = session_id.trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || trimmed.contains('\0')
    {
        return None;
    }
    let config_dir = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".claude")))?;
    let projects_dir = config_dir.join("projects");
    let file_name = format!("{trimmed}.jsonl");

    if !cwd.is_empty() {
        let encoded = encode_claude_project_path(cwd);
        let direct = projects_dir.join(encoded).join(&file_name);
        if direct.is_file() {
            return Some(direct);
        }
    }
    let entries = std::fs::read_dir(&projects_dir).ok()?;
    for entry in entries.flatten() {
        let candidate = entry.path().join(&file_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn encode_claude_project_path(cwd: &str) -> String {
    cwd.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn truncate_utf8(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

const REPLAY_TS_INTERNAL_KEY: &str = "_replay_ts_ms";

/// Parses an RFC 3339 / ISO 8601 timestamp string (e.g. `2026-08-17T13:26:45.365Z`
/// or `2026-08-17T21:26:45+08:00`) into UTC epoch milliseconds without external crates.
pub(crate) fn parse_rfc3339_ms(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.len() < 20 {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't' | b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: u32 = s.get(5..7)?.parse().ok()?;
    let day: u32 = s.get(8..10)?.parse().ok()?;
    let hour: u32 = s.get(11..13)?.parse().ok()?;
    let minute: u32 = s.get(14..16)?.parse().ok()?;
    let second: u32 = s.get(17..19)?.parse().ok()?;

    if !(1..=12).contains(&month)
        || day == 0
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let second = second.min(59);

    let mut pos = 19;
    let mut millis: u32 = 0;
    if bytes.get(pos) == Some(&b'.') {
        pos += 1;
        let frac_start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_digit() {
            pos += 1;
        }
        let frac = &s[frac_start..pos];
        if frac.is_empty() {
            return None;
        }
        let mut scale = 100u32;
        for ch in frac.bytes().take(3) {
            millis += u32::from(ch - b'0') * scale;
            scale /= 10;
        }
    }

    let tz_str = s.get(pos..)?.trim();
    let tz_offset_secs: i64 = if tz_str == "Z" || tz_str == "z" {
        0
    } else if tz_str.starts_with('+') || tz_str.starts_with('-') {
        let sign: i64 = if tz_str.starts_with('-') { -1 } else { 1 };
        let rest = &tz_str[1..];
        let (tz_h, tz_m): (i64, i64) = if rest.len() == 5 && rest.as_bytes()[2] == b':' {
            (rest[0..2].parse().ok()?, rest[3..5].parse().ok()?)
        } else if rest.len() == 4 {
            (rest[0..2].parse().ok()?, rest[2..4].parse().ok()?)
        } else {
            return None;
        };
        if !(0..=23).contains(&tz_h) || !(0..=59).contains(&tz_m) {
            return None;
        }
        sign * (tz_h * 3600 + tz_m * 60)
    } else {
        return None;
    };

    let days = days_from_civil(year, month, day);
    let secs = days
        .checked_mul(86_400)?
        .checked_add(i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second))?
        .checked_sub(tz_offset_secs)?;
    if secs < 0 {
        return None;
    }
    let ms = (secs as u64).checked_mul(1000)?.checked_add(u64::from(millis))?;
    (ms > 0).then_some(ms)
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Howard Hinnant's civil-from-epoch-days inverse (1970-01-01 => 0).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400; // [0, 399]
    let m = i64::from(month);
    let d = i64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146_097 + doe - 719_468
}

pub(crate) fn extract_timestamp_ms(val: Option<&Value>) -> Option<u64> {
    let v = val?;
    match v {
        Value::Number(n) => {
            let raw = n
                .as_u64()
                .or_else(|| n.as_f64().filter(|f| f.is_finite() && *f > 0.0).map(|f| f as u64))?;
            normalize_epoch_ts(raw)
        }
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return None;
            }
            if let Ok(raw) = trimmed.parse::<u64>() {
                return normalize_epoch_ts(raw);
            }
            parse_rfc3339_ms(trimmed)
        }
        _ => None,
    }
}

fn normalize_epoch_ts(raw: u64) -> Option<u64> {
    if raw >= 10_000_000_000 {
        // Epoch milliseconds (2001+); reject bogus microsecond/nanosecond values unless scaled.
        if raw >= 10_000_000_000_000_000 {
            Some(raw / 1_000_000)
        } else if raw >= 10_000_000_000_000 {
            Some(raw / 1_000)
        } else {
            Some(raw)
        }
    } else if raw >= 1_000_000_000 {
        Some(raw.saturating_mul(1000))
    } else {
        None
    }
}

pub(crate) fn extract_update_timestamp_ms(update: &Value) -> Option<u64> {
    const KEYS: &[&str] = &[
        "timestamp",
        "created_at_ms",
        "createdAtMs",
        "created_at",
        "createdAt",
        "completed_at_ms",
        "completedAtMs",
    ];
    for key in KEYS {
        if let Some(ts) = extract_timestamp_ms(update.get(*key)) {
            return Some(ts);
        }
    }
    if let Some(meta) = update.get("_meta") {
        for key in KEYS {
            if let Some(ts) = extract_timestamp_ms(meta.get(*key)) {
                return Some(ts);
            }
        }
    }
    None
}

pub(crate) fn stamp_replay_event_ts(ev: &mut Value, ts_ms: u64) {
    if ts_ms == 0 {
        return;
    }
    let Some(map) = ev.as_object_mut() else {
        return;
    };
    map.insert(REPLAY_TS_INTERNAL_KEY.into(), json!(ts_ms));
    map.remove("timestamp_unknown");
    match map.get("type").and_then(Value::as_str) {
        Some("user_message") => {
            map.insert("created_at_ms".into(), json!(ts_ms));
        }
        Some("agent_message_chunk") => {
            map.insert("completed_at_ms".into(), json!(ts_ms));
        }
        _ => {}
    }
}

pub(crate) fn event_replay_ts_ms(ev: &Value) -> Option<u64> {
    ev.get(REPLAY_TS_INTERNAL_KEY)
        .and_then(Value::as_u64)
        .filter(|&v| v > 0)
        .or_else(|| ev.get("created_at_ms").and_then(Value::as_u64).filter(|&v| v > 0))
        .or_else(|| ev.get("completed_at_ms").and_then(Value::as_u64).filter(|&v| v > 0))
}

/// Extracts the real historical timestamp for a replayed event before writing it onto the wire.
/// Removes internal bookkeeping keys; if no real timestamp is known, marks `timestamp_unknown: true`
/// and returns `None` so callers emit `wire.ts = 0` instead of fabricating the session-load time.
pub(crate) fn take_replay_event_wire_ts(ev: &mut Value) -> Option<u64> {
    let ts = event_replay_ts_ms(ev);
    if let Some(map) = ev.as_object_mut() {
        map.remove(REPLAY_TS_INTERNAL_KEY);
        if let Some(ts_ms) = ts {
            map.remove("timestamp_unknown");
            match map.get("type").and_then(Value::as_str) {
                Some("user_message") => {
                    map.insert("created_at_ms".into(), json!(ts_ms));
                }
                Some("agent_message_chunk") => {
                    map.insert("completed_at_ms".into(), json!(ts_ms));
                }
                _ => {}
            }
        } else {
            map.insert("timestamp_unknown".into(), json!(true));
        }
    }
    ts
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReplayRecordKind {
    User,
    Assistant,
    Thought,
    ToolCall,
    ToolResult,
}

#[derive(Debug, Clone)]
struct ReplayTimestampRecord {
    kind: ReplayRecordKind,
    tool_call_id: Option<String>,
    norm_text: String,
    ts_ms: u64,
}

fn normalize_match_text(raw: &str) -> String {
    let mut out = String::new();
    let mut last_ws = true;
    for ch in raw.chars() {
        if ch.is_whitespace() {
            if !last_ws {
                out.push(' ');
                last_ws = true;
            }
        } else {
            out.push(ch);
            last_ws = false;
        }
        if out.len() >= 256 {
            break;
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

fn replay_text_matches(ev_norm: &str, rec_norm: &str) -> bool {
    if ev_norm.is_empty() || rec_norm.is_empty() {
        return false;
    }
    if ev_norm == rec_norm {
        return true;
    }
    const MIN_PARTIAL_BYTES: usize = 12;
    (rec_norm.len() >= MIN_PARTIAL_BYTES
        && (ev_norm.starts_with(rec_norm) || ev_norm.ends_with(rec_norm)))
        || (ev_norm.len() >= MIN_PARTIAL_BYTES
            && (rec_norm.starts_with(ev_norm) || rec_norm.ends_with(ev_norm)))
}

fn apply_timestamp_records(events: &mut [Value], records: &[ReplayTimestampRecord]) {
    if events.is_empty() || records.is_empty() {
        return;
    }
    let mut tool_call_map: HashMap<&str, (usize, u64)> = HashMap::new();
    let mut tool_result_map: HashMap<&str, (usize, u64)> = HashMap::new();
    for (idx, rec) in records.iter().enumerate() {
        let Some(id) = rec.tool_call_id.as_deref() else {
            continue;
        };
        match rec.kind {
            ReplayRecordKind::ToolCall => {
                tool_call_map.insert(id, (idx, rec.ts_ms));
            }
            ReplayRecordKind::ToolResult => {
                tool_result_map.insert(id, (idx, rec.ts_ms));
            }
            _ => {}
        }
    }

    // Pass 1: anchor exact tool_call_id matches (unambiguous across truncated histories).
    let mut anchors: Vec<Option<usize>> = vec![None; events.len()];
    for (i, ev) in events.iter_mut().enumerate() {
        let ev_type = ev.get("type").and_then(Value::as_str).unwrap_or("");
        let Some(tcid) = ev.get("tool_call_id").and_then(Value::as_str) else {
            continue;
        };
        let matched = match ev_type {
            "tool_call" => tool_call_map.get(tcid).copied(),
            "tool_call_update" => tool_result_map
                .get(tcid)
                .or_else(|| tool_call_map.get(tcid))
                .copied(),
            _ => None,
        };
        if let Some((rec_idx, ts_ms)) = matched {
            anchors[i] = Some(rec_idx);
            if event_replay_ts_ms(ev).is_none() {
                stamp_replay_event_ts(ev, ts_ms);
            }
        }
    }

    // Pass 2: reverse-anchored monotonic text matching from tail backwards so histories
    // truncated to MAX_HISTORY_EVENTS align to the actual trailing turns, not turn 1.
    let mut upper_bound = records.len();
    for i in (0..events.len()).rev() {
        if let Some(a_idx) = anchors[i] {
            upper_bound = upper_bound.min(a_idx);
            continue;
        }
        if event_replay_ts_ms(&events[i]).is_some() {
            continue;
        }
        let target_kind = match events[i].get("type").and_then(Value::as_str) {
            Some("user_message") => ReplayRecordKind::User,
            Some("agent_message_chunk") => ReplayRecordKind::Assistant,
            Some("agent_thought_chunk") => ReplayRecordKind::Thought,
            _ => continue,
        };
        let norm = normalize_match_text(
            events[i].get("text").and_then(Value::as_str).unwrap_or(""),
        );
        if norm.is_empty() {
            continue;
        }
        let mut found: Option<(usize, u64)> = None;
        for r_idx in (0..upper_bound).rev() {
            let rec = &records[r_idx];
            if rec.kind != target_kind {
                continue;
            }
            if replay_text_matches(&norm, &rec.norm_text) {
                found = Some((r_idx, rec.ts_ms));
                break;
            }
        }
        if let Some((r_idx, ts_ms)) = found {
            stamp_replay_event_ts(&mut events[i], ts_ms);
            upper_bound = r_idx;
        }
    }
}

fn collect_claude_jsonl_timestamp_records(
    file_path: &Path,
    session_id: &str,
) -> Vec<ReplayTimestampRecord> {
    let Ok(file) = File::open(file_path) else {
        return Vec::new();
    };
    let reader = BufReader::new(file);
    let mut records = Vec::new();

    for line_res in reader.lines() {
        let Ok(line) = line_res else {
            continue;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if entry.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        if let Some(entry_sid) = entry.get("sessionId").and_then(Value::as_str)
            && !entry_sid.is_empty()
            && entry_sid != session_id
        {
            continue;
        }
        let Some(ts_ms) = extract_timestamp_ms(entry.get("timestamp")) else {
            continue;
        };
        let Some(entry_type) = entry.get("type").and_then(Value::as_str) else {
            continue;
        };
        if entry_type != "user" && entry_type != "assistant" {
            continue;
        }
        let Some(message) = entry.get("message") else {
            continue;
        };
        let role = message.get("role").and_then(Value::as_str).unwrap_or(entry_type);
        let Some(content) = message.get("content") else {
            continue;
        };

        if role == "user" {
            if let Some(text) = content.as_str() {
                let norm = normalize_match_text(text);
                if !norm.is_empty() {
                    records.push(ReplayTimestampRecord {
                        kind: ReplayRecordKind::User,
                        tool_call_id: None,
                        norm_text: norm,
                        ts_ms,
                    });
                }
            } else if let Some(blocks) = content.as_array() {
                let mut user_texts = Vec::new();
                for block in blocks {
                    match block.get("type").and_then(Value::as_str).unwrap_or("") {
                        "text" => {
                            if let Some(t) = block.get("text").and_then(Value::as_str)
                                && !t.trim().is_empty()
                            {
                                user_texts.push(t);
                            }
                        }
                        "tool_result" => {
                            if let Some(id) = block
                                .get("tool_use_id")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                            {
                                records.push(ReplayTimestampRecord {
                                    kind: ReplayRecordKind::ToolResult,
                                    tool_call_id: Some(id.to_string()),
                                    norm_text: String::new(),
                                    ts_ms,
                                });
                            }
                        }
                        _ => {}
                    }
                }
                if !user_texts.is_empty() {
                    let norm = normalize_match_text(&user_texts.join("\n"));
                    if !norm.is_empty() {
                        records.push(ReplayTimestampRecord {
                            kind: ReplayRecordKind::User,
                            tool_call_id: None,
                            norm_text: norm,
                            ts_ms,
                        });
                    }
                }
            }
        } else if role == "assistant" {
            if let Some(text) = content.as_str() {
                let norm = normalize_match_text(text);
                if !norm.is_empty() {
                    records.push(ReplayTimestampRecord {
                        kind: ReplayRecordKind::Assistant,
                        tool_call_id: None,
                        norm_text: norm,
                        ts_ms,
                    });
                }
            } else if let Some(blocks) = content.as_array() {
                for block in blocks {
                    match block.get("type").and_then(Value::as_str).unwrap_or("") {
                        "text" => {
                            if let Some(text) = block.get("text").and_then(Value::as_str) {
                                let norm = normalize_match_text(text);
                                if !norm.is_empty() {
                                    records.push(ReplayTimestampRecord {
                                        kind: ReplayRecordKind::Assistant,
                                        tool_call_id: None,
                                        norm_text: norm,
                                        ts_ms,
                                    });
                                }
                            }
                        }
                        "thinking" => {
                            if let Some(text) = block.get("thinking").and_then(Value::as_str) {
                                let norm = normalize_match_text(text);
                                if !norm.is_empty() {
                                    records.push(ReplayTimestampRecord {
                                        kind: ReplayRecordKind::Thought,
                                        tool_call_id: None,
                                        norm_text: norm,
                                        ts_ms,
                                    });
                                }
                            }
                        }
                        "tool_use" => {
                            if let Some(id) = block
                                .get("id")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                            {
                                records.push(ReplayTimestampRecord {
                                    kind: ReplayRecordKind::ToolCall,
                                    tool_call_id: Some(id.to_string()),
                                    norm_text: String::new(),
                                    ts_ms,
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    records
}

fn is_codex_harness_injected_user_text(text: &str) -> bool {
    let trimmed = text.trim_start();
    trimmed.starts_with("# AGENTS.md instructions for ")
        || trimmed.starts_with("<environment_context>")
        || trimmed.starts_with("<permissions instructions>")
        || trimmed.starts_with("<collaboration_mode>")
        || trimmed.starts_with("<user_instructions>")
        || trimmed.starts_with("<turn_aborted>")
}

fn extract_codex_message_text(payload: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(arr) = payload.get("content").and_then(Value::as_array) {
        for item in arr {
            if let Some(t) = item.get("text").and_then(Value::as_str)
                && !t.trim().is_empty()
            {
                parts.push(t);
            }
        }
    } else if let Some(t) = payload.get("content").and_then(Value::as_str)
        && !t.trim().is_empty()
    {
        parts.push(t);
    }
    parts.join("\n")
}

fn extract_codex_reasoning_text(payload: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(arr) = payload.get("summary").and_then(Value::as_array) {
        for item in arr {
            if let Some(t) = item
                .get("text")
                .and_then(Value::as_str)
                .or_else(|| item.as_str())
                && !t.trim().is_empty()
            {
                parts.push(t);
            }
        }
    }
    parts.join("\n")
}

/// Fallback replay reader for Codex rollout JSONL files when `session/fork`
/// followed by `session/load` / `_session/read` yields no replay events (for
/// example, a freshly forked cross-provider thread whose rollout has not been
/// materialized yet).
pub(crate) fn read_codex_session_replay_events(
    session_id: &str,
    max_events: usize,
    max_text_bytes: usize,
) -> Vec<Value> {
    let Some(path) = find_codex_session_file(session_id) else {
        return Vec::new();
    };
    read_codex_jsonl_replay_events(&path, max_events, max_text_bytes)
}

pub(crate) fn read_codex_jsonl_replay_events(
    file_path: &Path,
    max_events: usize,
    max_text_bytes: usize,
) -> Vec<Value> {
    if max_events == 0 {
        return Vec::new();
    }
    let Ok(file) = File::open(file_path) else {
        return Vec::new();
    };
    const MAX_JSONL_LINE_BYTES: usize = 4 * 1024 * 1024;
    let mut reader = BufReader::new(file);
    let mut events: VecDeque<Value> = VecDeque::with_capacity(max_events.min(2048));
    let mut push_bounded = |ev: Value| {
        if events.len() >= max_events {
            events.pop_front();
        }
        events.push_back(ev);
    };
    let mut turn_seq: u64 = 0;
    let mut active_turn_id = String::new();
    let mut raw_line = Vec::new();

    loop {
        raw_line.clear();
        let Ok(n) = reader.read_until(b'\n', &mut raw_line) else {
            break;
        };
        if n == 0 {
            break;
        }
        if raw_line.len() > MAX_JSONL_LINE_BYTES {
            continue;
        }
        let Ok(line) = std::str::from_utf8(&raw_line) else {
            continue;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if entry.get("type").and_then(Value::as_str) != Some("response_item") {
            continue;
        }
        let Some(payload) = entry.get("payload") else {
            continue;
        };
        let ts_ms = extract_timestamp_ms(entry.get("timestamp"));
        let payload_type = payload.get("type").and_then(Value::as_str).unwrap_or("");
        match payload_type {
            "message" => {
                let role = payload.get("role").and_then(Value::as_str).unwrap_or("");
                let text = extract_codex_message_text(payload);
                if text.trim().is_empty() {
                    continue;
                }
                match role {
                    "user" => {
                        if is_codex_harness_injected_user_text(&text) {
                            continue;
                        }
                        turn_seq += 1;
                        active_turn_id = format!("replay-{turn_seq}");
                        let mut ev = json!({
                            "type": "user_message",
                            "turn_id": active_turn_id,
                            "text": truncate_utf8(&text, max_text_bytes),
                            "replayed": true,
                        });
                        if let Some(ts) = ts_ms {
                            stamp_replay_event_ts(&mut ev, ts);
                        }
                        push_bounded(ev);
                    }
                    "assistant" => {
                        let mut ev = json!({
                            "type": "agent_message_chunk",
                            "turn_id": active_turn_id,
                            "text": truncate_utf8(&text, max_text_bytes),
                            "replayed": true,
                        });
                        if let Some(ts) = ts_ms {
                            stamp_replay_event_ts(&mut ev, ts);
                        }
                        push_bounded(ev);
                    }
                    _ => {}
                }
            }
            "reasoning" => {
                let text = extract_codex_reasoning_text(payload);
                if text.trim().is_empty() {
                    continue;
                }
                let mut ev = json!({
                    "type": "agent_thought_chunk",
                    "turn_id": active_turn_id,
                    "text": truncate_utf8(&text, max_text_bytes),
                    "replayed": true,
                });
                if let Some(ts) = ts_ms {
                    stamp_replay_event_ts(&mut ev, ts);
                }
                push_bounded(ev);
            }
            "function_call" | "custom_tool_call" => {
                let Some(call_id) = payload
                    .get("call_id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let title = payload
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("tool");
                let mut ev = json!({
                    "type": "tool_call",
                    "turn_id": active_turn_id,
                    "tool_call_id": call_id,
                    "title": title,
                    "status": "in_progress",
                    "replayed": true,
                });
                if let Some(ts) = ts_ms {
                    stamp_replay_event_ts(&mut ev, ts);
                }
                push_bounded(ev);
            }
            "function_call_output" | "custom_tool_call_output" => {
                let Some(call_id) = payload
                    .get("call_id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let output = payload
                    .get("output")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let mut ev = json!({
                    "type": "tool_call_update",
                    "turn_id": active_turn_id,
                    "tool_call_id": call_id,
                    "status": "completed",
                    "content": truncate_utf8(output, max_text_bytes),
                    "replayed": true,
                });
                if let Some(ts) = ts_ms {
                    stamp_replay_event_ts(&mut ev, ts);
                }
                push_bounded(ev);
            }
            _ => {}
        }
    }

    events.into_iter().collect()
}

fn find_codex_session_file(session_id: &str) -> Option<PathBuf> {
    let trimmed = session_id.trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || trimmed.contains('\0')
    {
        return None;
    }
    let codex_home = std::env::var_os("CODEX_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".codex")))?;
    let sessions_dir = codex_home.join("sessions");
    find_codex_session_file_in(&sessions_dir, trimmed, 0)
}

/// Legacy `omtc` `responses_bridge` versions wrote upstream thinking blocks
/// into Codex rollouts as `reasoning.content: [{"type":"reasoning_text",...}]`.
/// OpenAI's `/responses` and `/responses/compact` endpoints reject any
/// `reasoning.content` array with length > 0 (`array_above_max_length`).
///
/// Before opening/forking a Codex thread back onto the default OpenAI provider,
/// walk its `history_base` chain and rewrite those legacy lines in-place using
/// exact byte-length-preserving padding so `history_base.end_byte_offset` and
/// SQLite `rollout_byte_offset` pointers remain bit-for-bit valid.
pub(crate) fn sanitize_codex_rollout_reasoning_content(session_id: &str) -> usize {
    let mut visited = std::collections::HashSet::new();
    let mut cur = Some(session_id.to_string());
    let mut total_sanitized = 0usize;
    for _ in 0..16 {
        let Some(tid) = cur.take() else {
            break;
        };
        if !visited.insert(tid.clone()) {
            break;
        }
        let Some(path) = find_codex_session_file(&tid) else {
            break;
        };
        let (count, parent_tid) = sanitize_codex_jsonl_reasoning_content_file(&path);
        total_sanitized += count;
        cur = parent_tid;
    }
    if total_sanitized > 0 {
        tracing::info!(
            acp_session_id = %session_id,
            sanitized_items = total_sanitized,
            "sanitized legacy reasoning.content items in Codex rollout before OpenAI resume"
        );
    }
    total_sanitized
}

fn sanitize_codex_jsonl_reasoning_content_file(path: &Path) -> (usize, Option<String>) {
    let Ok(raw) = std::fs::read(path) else {
        return (0, None);
    };
    let mut parent_tid: Option<String> = None;
    let mut out = Vec::with_capacity(raw.len());
    let mut sanitized = 0usize;
    let mut pos = 0usize;
    let mut line_idx = 0usize;

    while pos < raw.len() {
        let line_start = pos;
        while pos < raw.len() && raw[pos] != b'\n' {
            pos += 1;
        }
        let has_lf = pos < raw.len() && raw[pos] == b'\n';
        let line_end = if has_lf { pos + 1 } else { pos };
        pos = line_end;

        let full_line = &raw[line_start..line_end];
        let (json_part, eol) = if full_line.ends_with(b"\r\n") {
            (&full_line[..full_line.len() - 2], &b"\r\n"[..])
        } else if full_line.ends_with(b"\n") {
            (&full_line[..full_line.len() - 1], &b"\n"[..])
        } else {
            (full_line, &b""[..])
        };

        if line_idx == 0
            && let Ok(meta) = serde_json::from_slice::<Value>(json_part)
            && meta.get("type").and_then(Value::as_str) == Some("session_meta")
        {
            parent_tid = meta
                .pointer("/payload/history_base/thread_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
        }
        line_idx += 1;

        if json_part
            .windows(b"reasoning_text".len())
            .any(|w| w == b"reasoning_text")
            && let Some(rewritten) = rewrite_legacy_codex_reasoning_line(json_part)
        {
            out.extend_from_slice(&rewritten);
            out.extend_from_slice(eol);
            sanitized += 1;
        } else {
            out.extend_from_slice(full_line);
        }
    }

    if sanitized > 0 && out.len() == raw.len() {
        if let Some(dir) = path.parent() {
            let tmp_name = format!(
                ".{}.omt-sanitize-{}.tmp",
                path.file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("rollout"),
                std::process::id()
            );
            let tmp_path = dir.join(tmp_name);
            let write_ok = std::fs::write(&tmp_path, &out).is_ok()
                && std::fs::rename(&tmp_path, path).is_ok();
            if !write_ok {
                let _ = std::fs::remove_file(&tmp_path);
                return (0, parent_tid);
            }
        }
    } else if sanitized > 0 {
        return (0, parent_tid);
    }

    (sanitized, parent_tid)
}

fn rewrite_legacy_codex_reasoning_line(json_part: &[u8]) -> Option<Vec<u8>> {
    let mut obj: Value = serde_json::from_slice(json_part).ok()?;
    if obj.get("type").and_then(Value::as_str) != Some("response_item") {
        return None;
    }
    let payload = obj.get_mut("payload")?.as_object_mut()?;
    if payload.get("type").and_then(Value::as_str) != Some("reasoning") {
        return None;
    }
    let content = payload.get("content")?.as_array()?;
    if content.is_empty() {
        return None;
    }
    let mut summary_items = Vec::new();
    for part in content {
        if let Some(text) = part
            .get("text")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            summary_items.push(json!({"type": "summary_text", "text": text}));
        }
    }
    payload.remove("content");
    let orig_summary = payload.get("summary").cloned();
    let summary_empty = orig_summary
        .as_ref()
        .and_then(Value::as_array)
        .is_none_or(Vec::is_empty);
    if summary_empty && !summary_items.is_empty() {
        payload.insert("summary".into(), Value::Array(summary_items));
    }

    let mut serialized = serde_json::to_vec(&obj).ok()?;
    if serialized.len() > json_part.len() {
        // Fallback: drop `content` while keeping original `summary` so the
        // rewritten line is guaranteed to fit within the original byte span.
        if let Some(payload) = obj.get_mut("payload").and_then(Value::as_object_mut) {
            match orig_summary {
                Some(s) => {
                    payload.insert("summary".into(), s);
                }
                None => {
                    payload.insert("summary".into(), json!([]));
                }
            }
        }
        serialized = serde_json::to_vec(&obj).ok()?;
        if serialized.len() > json_part.len() {
            return None;
        }
    }
    // Pad trailing ASCII spaces before newline so every line's byte offset in
    // the JSONL file stays bit-for-bit identical.
    serialized.resize(json_part.len(), b' ');
    Some(serialized)
}

fn find_codex_session_file_in(dir: &Path, session_id: &str, depth: usize) -> Option<PathBuf> {
    if depth > 4 {
        return None;
    }
    let entries = std::fs::read_dir(dir).ok()?;
    let mut subdirs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            subdirs.push(path);
        } else if let Some(name) = path.file_name().and_then(|n| n.to_str())
            && name.ends_with(".jsonl")
            && name.contains(session_id)
        {
            return Some(path);
        }
    }
    // Search newest year/month/day directories first.
    subdirs.sort();
    for sub in subdirs.into_iter().rev() {
        if let Some(found) = find_codex_session_file_in(&sub, session_id, depth + 1) {
            return Some(found);
        }
    }
    None
}

fn collect_codex_jsonl_timestamp_records(file_path: &Path) -> Vec<ReplayTimestampRecord> {
    let Ok(file) = File::open(file_path) else {
        return Vec::new();
    };
    let reader = BufReader::new(file);
    let mut records = Vec::new();

    for line_res in reader.lines() {
        let Ok(line) = line_res else {
            continue;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let Some(ts_ms) = extract_timestamp_ms(entry.get("timestamp")) else {
            continue;
        };
        let entry_type = entry.get("type").and_then(Value::as_str).unwrap_or("");
        let Some(payload) = entry.get("payload") else {
            continue;
        };
        let payload_type = payload.get("type").and_then(Value::as_str).unwrap_or("");

        match entry_type {
            "response_item" => match payload_type {
                "message" => {
                    let role = payload.get("role").and_then(Value::as_str).unwrap_or("");
                    let kind = match role {
                        "user" => ReplayRecordKind::User,
                        "assistant" => ReplayRecordKind::Assistant,
                        _ => continue,
                    };
                    let mut texts = Vec::new();
                    if let Some(arr) = payload.get("content").and_then(Value::as_array) {
                        for item in arr {
                            if let Some(t) = item.get("text").and_then(Value::as_str)
                                && !t.trim().is_empty()
                            {
                                texts.push(t);
                            }
                        }
                    } else if let Some(t) = payload.get("content").and_then(Value::as_str)
                        && !t.trim().is_empty()
                    {
                        texts.push(t);
                    }
                    if !texts.is_empty() {
                        let norm = normalize_match_text(&texts.join("\n"));
                        if !norm.is_empty() {
                            records.push(ReplayTimestampRecord {
                                kind,
                                tool_call_id: None,
                                norm_text: norm,
                                ts_ms,
                            });
                        }
                    }
                }
                "function_call" | "custom_tool_call" => {
                    if let Some(id) = payload
                        .get("call_id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        records.push(ReplayTimestampRecord {
                            kind: ReplayRecordKind::ToolCall,
                            tool_call_id: Some(id.to_string()),
                            norm_text: String::new(),
                            ts_ms,
                        });
                    }
                }
                "function_call_output" | "custom_tool_call_output" => {
                    if let Some(id) = payload
                        .get("call_id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        records.push(ReplayTimestampRecord {
                            kind: ReplayRecordKind::ToolResult,
                            tool_call_id: Some(id.to_string()),
                            norm_text: String::new(),
                            ts_ms,
                        });
                    }
                }
                "reasoning" => {
                    if let Some(arr) = payload.get("summary").and_then(Value::as_array) {
                        for item in arr {
                            if let Some(t) = item.get("text").and_then(Value::as_str) {
                                let norm = normalize_match_text(t);
                                if !norm.is_empty() {
                                    records.push(ReplayTimestampRecord {
                                        kind: ReplayRecordKind::Thought,
                                        tool_call_id: None,
                                        norm_text: norm,
                                        ts_ms,
                                    });
                                }
                            }
                        }
                    }
                }
                _ => {}
            },
            "event_msg" => match payload_type {
                "user_message" => {
                    if let Some(t) = payload.get("message").and_then(Value::as_str) {
                        let norm = normalize_match_text(t);
                        if !norm.is_empty() {
                            records.push(ReplayTimestampRecord {
                                kind: ReplayRecordKind::User,
                                tool_call_id: None,
                                norm_text: norm,
                                ts_ms,
                            });
                        }
                    }
                }
                "agent_message" => {
                    if let Some(t) = payload.get("message").and_then(Value::as_str) {
                        let norm = normalize_match_text(t);
                        if !norm.is_empty() {
                            records.push(ReplayTimestampRecord {
                                kind: ReplayRecordKind::Assistant,
                                tool_call_id: None,
                                norm_text: norm,
                                ts_ms,
                            });
                        }
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
    records
}

/// Recovers real historical timestamps for ACP replay events from the agent's local
/// session log (Claude JSONL / Codex rollout JSONL) when the ACP adapter omits timestamps.
pub(crate) fn hydrate_replay_timestamps(
    agent_id: &str,
    candidate_session_ids: &[String],
    cwd: &str,
    events: &mut [Value],
) {
    if events.is_empty() || events.iter().all(|ev| event_replay_ts_ms(ev).is_some()) {
        return;
    }
    let records = if agent_id.eq_ignore_ascii_case("claude")
        || agent_id.eq_ignore_ascii_case("claude-code")
    {
        candidate_session_ids
            .iter()
            .filter(|sid| !sid.trim().is_empty())
            .find_map(|sid| {
                let path = find_claude_session_file(sid, cwd)?;
                let recs = collect_claude_jsonl_timestamp_records(&path, sid);
                (!recs.is_empty()).then_some(recs)
            })
            .unwrap_or_default()
    } else if agent_id.eq_ignore_ascii_case("codex") {
        candidate_session_ids
            .iter()
            .filter(|sid| !sid.trim().is_empty())
            .find_map(|sid| {
                let path = find_codex_session_file(sid)?;
                let recs = collect_codex_jsonl_timestamp_records(&path);
                (!recs.is_empty()).then_some(recs)
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    if !records.is_empty() {
        apply_timestamp_records(events, &records);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::TempDir;

    #[test]
    fn codex_active_writer_error_detection_and_cmdline_classification() {
        assert!(is_codex_active_writer_error(
            "ACP 'session/load' error: Invalid request: This Codex session is in use by another Codex client"
        ));
        assert!(is_codex_active_writer_error(
            "thread 01a2 already has an active writer"
        ));
        assert!(!is_codex_active_writer_error("Session not found"));
        assert!(is_codex_managed_daemon_cmdline(
            "/home/u/.codex/bin/codex app-server --listen unix:// --managed-daemon"
        ));
        assert!(!is_codex_managed_daemon_cmdline(
            "/usr/bin/codex app-server"
        ));
        assert!(is_codex_model_provider_mismatch_error(
            "ACP 'session/load' error: Invalid request: This chat uses model provider \"openai\" and cannot continue on \"omt_proxy\"."
        ));
        assert!(is_codex_model_provider_mismatch_error(
            "Cannot change this thread's model provider from `openai` to `omt_proxy` on resume"
        ));
        assert!(!is_codex_model_provider_mismatch_error("Session not found"));
    }

    #[test]
    fn codex_jsonl_replay_skips_harness_wrappers_and_replays_turns() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("rollout-test.jsonl");
        let mut f = std::fs::File::create(&path).unwrap();
        for line in [
            json!({"timestamp":"2026-12-25T06:31:07.000Z","type":"session_meta","payload":{"id":"t1","model_provider":"openai"}}),
            json!({"timestamp":"2026-12-25T06:31:08.000Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"# AGENTS.md instructions for /repo\n<INSTRUCTIONS>rules</INSTRUCTIONS>"}]}}),
            json!({"timestamp":"2026-12-25T06:31:09.000Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Check the bug"}]}}),
            json!({"timestamp":"2026-12-25T06:31:10.000Z","type":"response_item","payload":{"type":"reasoning","summary":[{"text":"Inspecting logs"}]}}),
            json!({"timestamp":"2026-12-25T06:31:11.000Z","type":"response_item","payload":{"type":"function_call","call_id":"c1","name":"shell"}}),
            json!({"timestamp":"2026-12-25T06:31:12.000Z","type":"response_item","payload":{"type":"function_call_output","call_id":"c1","output":"ok"}}),
            json!({"timestamp":"2026-12-25T06:31:13.000Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Fixed it."}]}}),
        ] {
            writeln!(f, "{line}").unwrap();
        }
        let events = read_codex_jsonl_replay_events(&path, 50, 4096);
        let types: Vec<&str> = events.iter().filter_map(|e| e["type"].as_str()).collect();
        assert_eq!(
            types,
            vec!["user_message", "agent_thought_chunk", "tool_call", "tool_call_update", "agent_message_chunk"]
        );
        assert_eq!(events[0]["text"], "Check the bug");
        assert_eq!(events[4]["text"], "Fixed it.");
        assert_eq!(events[0]["replayed"], true);
    }

    #[tokio::test]
    async fn wait_for_codex_writer_lock_release_unblocks_when_flock_drops() {
        let dir = TempDir::new().unwrap();
        let lock_path = dir.path().join("01a2-test.lock");
        let holder = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .unwrap();
        holder.lock_exclusive().unwrap();

        assert!(!is_writer_lock_free(&lock_path));

        let release_handle = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(120)).await;
            let _ = holder.unlock();
            drop(holder);
        });

        let released = wait_for_codex_writer_lock_release(
            &lock_path,
            Duration::from_secs(2),
            Duration::from_millis(30),
            || false,
        )
        .await;
        release_handle.await.unwrap();
        assert!(released);
        assert!(is_writer_lock_free(&lock_path));
    }

    #[test]
    fn read_claude_jsonl_replay_events_extracts_conversation_and_skips_sidechain() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("sess-1.jsonl");
        let mut f = File::create(&path).unwrap();
        writeln!(
            f,
            "{}",
            json!({
                "type": "user",
                "sessionId": "sess-1",
                "message": {"role": "user", "content": "Hello Claude"}
            })
        )
        .unwrap();
        writeln!(
            f,
            "{}",
            json!({
                "type": "assistant",
                "sessionId": "sess-1",
                "isSidechain": true,
                "message": {"role": "assistant", "content": "Sidechain ignored"}
            })
        )
        .unwrap();
        writeln!(
            f,
            "{}",
            json!({
                "type": "assistant",
                "sessionId": "sess-1",
                "message": {
                    "role": "assistant",
                    "content": [
                        {"type": "thinking", "thinking": "Plan step"},
                        {"type": "tool_use", "id": "tu-1", "name": "Read", "input": {"file_path": "a.rs"}},
                        {"type": "text", "text": "Done reading."}
                    ]
                }
            })
        )
        .unwrap();
        writeln!(
            f,
            "{}",
            json!({
                "type": "user",
                "sessionId": "sess-1",
                "message": {
                    "role": "user",
                    "content": [
                        {"type": "tool_result", "tool_use_id": "tu-1", "content": "fn main() {}"}
                    ]
                }
            })
        )
        .unwrap();

        let events = read_claude_jsonl_replay_events(&path, "sess-1", 100, 4096);
        assert_eq!(events.len(), 5);
        assert_eq!(events[0]["type"], "user_message");
        assert_eq!(events[0]["text"], "Hello Claude");
        assert_eq!(events[1]["type"], "agent_thought_chunk");
        assert_eq!(events[1]["text"], "Plan step");
        assert_eq!(events[2]["type"], "tool_call");
        assert_eq!(events[2]["tool_call_id"], "tu-1");
        assert_eq!(events[3]["type"], "agent_message_chunk");
        assert_eq!(events[3]["text"], "Done reading.");
        assert_eq!(events[4]["type"], "tool_call_update");
        assert_eq!(events[4]["tool_call_id"], "tu-1");
        assert_eq!(events[4]["status"], "completed");
    }

    #[test]
    fn parse_rfc3339_ms_handles_utc_fraction_offset_and_leap_years() {
        // 1970-01-01T00:00:01Z => 1000ms
        assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:01Z"), Some(1_000));
        // 2024-02-29T12:34:56.789Z (leap day)
        assert_eq!(
            parse_rfc3339_ms("2024-02-29T12:34:56.789Z"),
            Some(1_709_210_096_789)
        );
        // Same instant with +08:00 offset
        assert_eq!(
            parse_rfc3339_ms("2024-02-29T20:34:56.789+08:00"),
            Some(1_709_210_096_789)
        );
        // Reject invalid dates
        assert_eq!(parse_rfc3339_ms("2023-02-29T00:00:00Z"), None);
        assert_eq!(parse_rfc3339_ms("not-a-timestamp"), None);
    }

    #[test]
    fn hydrate_claude_replay_timestamps_aligns_tail_truncated_history() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("sess-tail.jsonl");
        let mut f = File::create(&path).unwrap();
        // Turn 1 (old, evicted from replay window) has identical short text "继续"
        writeln!(
            f,
            "{}",
            json!({
                "type": "user",
                "sessionId": "sess-tail",
                "timestamp": "2026-08-17T10:00:00.000Z",
                "message": {"role": "user", "content": "继续"}
            })
        )
        .unwrap();
        writeln!(
            f,
            "{}",
            json!({
                "type": "assistant",
                "sessionId": "sess-tail",
                "timestamp": "2026-08-17T10:01:00.000Z",
                "message": {"role": "assistant", "content": [{"type": "text", "text": "旧回复"}]}
            })
        )
        .unwrap();
        // Turn 2 (kept in replay window) also says "继续", followed by tool_use + final reply
        writeln!(
            f,
            "{}",
            json!({
                "type": "user",
                "sessionId": "sess-tail",
                "timestamp": "2026-08-18T13:26:45.365Z",
                "message": {"role": "user", "content": "继续"}
            })
        )
        .unwrap();
        writeln!(
            f,
            "{}",
            json!({
                "type": "assistant",
                "sessionId": "sess-tail",
                "timestamp": "2026-08-18T13:26:58.828Z",
                "message": {
                    "role": "assistant",
                    "content": [
                        {"type": "tool_use", "id": "toolu_tail_1", "name": "Read", "input": {"file_path": "x.rs"}}
                    ]
                }
            })
        )
        .unwrap();
        writeln!(
            f,
            "{}",
            json!({
                "type": "user",
                "sessionId": "sess-tail",
                "timestamp": "2026-08-18T13:27:05.000Z",
                "message": {
                    "role": "user",
                    "content": [{"type": "tool_result", "tool_use_id": "toolu_tail_1", "content": "ok"}]
                }
            })
        )
        .unwrap();
        writeln!(
            f,
            "{}",
            json!({
                "type": "assistant",
                "sessionId": "sess-tail",
                "timestamp": "2026-08-18T13:30:23.399Z",
                "message": {"role": "assistant", "content": [{"type": "text", "text": "已完成分析。"}]}
            })
        )
        .unwrap();

        let records = collect_claude_jsonl_timestamp_records(&path, "sess-tail");
        let mut replayed = vec![
            json!({"type": "user_message", "turn_id": "replay-2", "text": "继续", "replayed": true}),
            json!({"type": "tool_call", "turn_id": "replay-2", "tool_call_id": "toolu_tail_1", "title": "Read"}),
            json!({"type": "tool_call_update", "turn_id": "replay-2", "tool_call_id": "toolu_tail_1", "status": "completed"}),
            json!({"type": "agent_message_chunk", "turn_id": "replay-2", "text": "已完成分析。", "replayed": true}),
        ];
        apply_timestamp_records(&mut replayed, &records);

        assert_eq!(
            take_replay_event_wire_ts(&mut replayed[0]),
            parse_rfc3339_ms("2026-08-18T13:26:45.365Z"),
            "must match turn 2's timestamp, not evicted turn 1"
        );
        assert_eq!(
            replayed[0]["created_at_ms"].as_u64(),
            parse_rfc3339_ms("2026-08-18T13:26:45.365Z")
        );
        assert_eq!(
            take_replay_event_wire_ts(&mut replayed[1]),
            parse_rfc3339_ms("2026-08-18T13:26:58.828Z")
        );
        assert_eq!(
            take_replay_event_wire_ts(&mut replayed[2]),
            parse_rfc3339_ms("2026-08-18T13:27:05.000Z")
        );
        assert_eq!(
            take_replay_event_wire_ts(&mut replayed[3]),
            parse_rfc3339_ms("2026-08-18T13:30:23.399Z")
        );
        assert_eq!(
            replayed[3]["completed_at_ms"].as_u64(),
            parse_rfc3339_ms("2026-08-18T13:30:23.399Z")
        );
        assert!(replayed[0].get(REPLAY_TS_INTERNAL_KEY).is_none());
    }

    #[test]
    fn hydrate_codex_replay_timestamps_from_rollout_jsonl() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("rollout-2026-12-13-codex-sid-1.jsonl");
        let mut f = File::create(&path).unwrap();
        writeln!(
            f,
            "{}",
            json!({
                "timestamp": "2026-12-13T12:01:19.462Z",
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "检查磁盘占用"}]
                }
            })
        )
        .unwrap();
        writeln!(
            f,
            "{}",
            json!({
                "timestamp": "2026-12-13T12:06:23.525Z",
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": "扫描完成，详情如下。"}]
                }
            })
        )
        .unwrap();

        let records = collect_codex_jsonl_timestamp_records(&path);
        let mut replayed = vec![
            json!({"type": "user_message", "turn_id": "replay-1", "text": "检查磁盘占用", "replayed": true}),
            json!({"type": "agent_message_chunk", "turn_id": "replay-1", "text": "扫描完成，详情如下。", "replayed": true}),
        ];
        apply_timestamp_records(&mut replayed, &records);

        assert_eq!(
            take_replay_event_wire_ts(&mut replayed[0]),
            parse_rfc3339_ms("2026-12-13T12:01:19.462Z")
        );
        assert_eq!(
            take_replay_event_wire_ts(&mut replayed[1]),
            parse_rfc3339_ms("2026-12-13T12:06:23.525Z")
        );
    }

    #[test]
    fn sanitize_codex_rollout_rewrites_legacy_reasoning_content_preserving_byte_offsets() {
        let dir = TempDir::new().unwrap();
        let parent_path = dir
            .path()
            .join("rollout-2026-12-31T08-43-35-parent-sid-1.jsonl");
        let child_path = dir
            .path()
            .join("rollout-2027-01-01T04-57-30-child-sid-2.jsonl");

        let meta_line = json!({
            "timestamp": "2026-12-31T08:43:35.000Z",
            "ordinal": 1,
            "type": "session_meta",
            "payload": {"id": "parent-sid-1", "model_provider": "omt_proxy"}
        })
        .to_string();
        let reasoning_line = json!({
            "timestamp": "2026-12-31T08:43:36.000Z",
            "ordinal": 2,
            "type": "response_item",
            "payload": {
                "type": "reasoning",
                "id": "rs_resp_msg_1_0",
                "summary": [],
                "content": [{"type": "reasoning_text", "text": "Checking layout and logs"}]
            }
        })
        .to_string();
        let msg_line = json!({
            "timestamp": "2026-12-31T08:43:37.000Z",
            "ordinal": 3,
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": "All good."}]
            }
        })
        .to_string();

        let parent_raw = format!("{meta_line}\n{reasoning_line}\n{msg_line}\n");
        let orig_len = parent_raw.len();
        let orig_msg_offset = parent_raw.find(&msg_line).unwrap();
        std::fs::write(&parent_path, &parent_raw).unwrap();

        let child_meta = json!({
            "timestamp": "2027-01-01T04:57:30.000Z",
            "ordinal": 4,
            "type": "session_meta",
            "payload": {
                "id": "child-sid-2",
                "model_provider": "openai",
                "history_base": {
                    "thread_id": "parent-sid-1",
                    "end_ordinal_exclusive": 4,
                    "end_byte_offset": orig_len
                }
            }
        })
        .to_string();
        std::fs::write(&child_path, format!("{child_meta}\n")).unwrap();

        let (child_count, parent_tid) = sanitize_codex_jsonl_reasoning_content_file(&child_path);
        assert_eq!(child_count, 0);
        assert_eq!(parent_tid.as_deref(), Some("parent-sid-1"));

        let (parent_count, grand_parent) = sanitize_codex_jsonl_reasoning_content_file(&parent_path);
        assert_eq!(parent_count, 1);
        assert_eq!(grand_parent, None);

        let updated = std::fs::read_to_string(&parent_path).unwrap();
        assert_eq!(updated.len(), orig_len, "file byte length must not drift");
        assert_eq!(
            updated.find(&msg_line).unwrap(),
            orig_msg_offset,
            "subsequent line byte offsets must stay bit-for-bit identical"
        );
        let parsed_reasoning: Value =
            serde_json::from_str(updated.lines().nth(1).unwrap()).unwrap();
        assert!(parsed_reasoning["payload"].get("content").is_none());
        assert_eq!(
            parsed_reasoning["payload"]["summary"],
            json!([{"type": "summary_text", "text": "Checking layout and logs"}])
        );

        // Second pass is a no-op.
        let (second_count, _) = sanitize_codex_jsonl_reasoning_content_file(&parent_path);
        assert_eq!(second_count, 0);
    }
}

use super::*;

pub(super) fn parse_acp_session_list_result(
    agent_id: &str,
    reply: &Value,
    supports_list: bool,
    supports_load: bool,
    supports_fork: bool,
) -> AcpSessionListPage {
    let mut sessions = Vec::new();
    if let Some(arr) = reply.get("sessions").and_then(Value::as_array) {
        for item in arr.iter().take(100) {
            let Some(sid) = item
                .get("sessionId")
                .or_else(|| item.get("session_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let cwd = item
                .get("cwd")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let title = item
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let updated_at = item
                .get("updatedAt")
                .or_else(|| item.get("updated_at"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            sessions.push(AcpHistoricalSessionInfo {
                session_id: sid.to_string(),
                cwd,
                title: sanitize_historical_session_title(&title, 200),
                updated_at,
            });
        }
    }
    let next_cursor = reply
        .get("nextCursor")
        .or_else(|| reply.get("next_cursor"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    AcpSessionListPage {
        agent_id: agent_id.to_string(),
        sessions,
        next_cursor,
        supports_list,
        supports_load,
        supports_fork,
    }
}

pub(super) fn is_rpc_timeout_err(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("timed out") || lower.contains("timeout")
}

const SESSION_LIST_CACHE_TTL: Duration = Duration::from_secs(30);

type SessionListCacheKey = (String, String, String);
type SessionListInflightMap = HashMap<
    SessionListCacheKey,
    tokio::sync::broadcast::Sender<Result<AcpSessionListPage, String>>,
>;

pub(super) fn session_list_cache_key(
    agent_id: &str,
    cwd: Option<&str>,
    cursor: Option<&str>,
) -> SessionListCacheKey {
    (
        agent_id.trim().to_ascii_lowercase(),
        cwd.map(str::trim).unwrap_or("").to_string(),
        cursor.map(str::trim).unwrap_or("").to_string(),
    )
}

pub(super) fn session_list_cache_store()
-> &'static StdMutex<HashMap<SessionListCacheKey, (std::time::Instant, AcpSessionListPage)>> {
    static CACHE: std::sync::OnceLock<
        StdMutex<HashMap<SessionListCacheKey, (std::time::Instant, AcpSessionListPage)>>,
    > = std::sync::OnceLock::new();
    CACHE.get_or_init(|| StdMutex::new(HashMap::new()))
}

pub(super) fn session_list_inflight_store() -> &'static StdMutex<SessionListInflightMap> {
    static INFLIGHT: std::sync::OnceLock<StdMutex<SessionListInflightMap>> =
        std::sync::OnceLock::new();
    INFLIGHT.get_or_init(|| StdMutex::new(HashMap::new()))
}

pub(super) fn session_list_cache_get(key: &SessionListCacheKey) -> Option<AcpSessionListPage> {
    let mut guard = session_list_cache_store()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (ts, page) = guard.get(key)?;
    if ts.elapsed() < SESSION_LIST_CACHE_TTL {
        return Some(page.clone());
    }
    guard.remove(key);
    None
}

pub(super) fn session_list_cache_put(key: SessionListCacheKey, page: AcpSessionListPage) {
    let mut guard = session_list_cache_store()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if guard.len() >= 64 {
        guard.retain(|_, (ts, _)| ts.elapsed() < SESSION_LIST_CACHE_TTL);
    }
    guard.insert(key, (std::time::Instant::now(), page));
}

fn session_list_cache_lookup_title(agent_id: &str, session_id: &str) -> Option<String> {
    let want_agent = agent_id.trim().to_ascii_lowercase();
    let want_sid = session_id.trim();
    if want_sid.is_empty() {
        return None;
    }
    let guard = session_list_cache_store()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for ((cached_agent, _, _), (_, page)) in guard.iter() {
        if cached_agent != &want_agent {
            continue;
        }
        if let Some(item) = page.sessions.iter().find(|s| s.session_id == want_sid) {
            let clean = sanitize_historical_session_title(&item.title, 120);
            if !clean.is_empty() {
                return Some(clean);
            }
        }
    }
    None
}

pub(super) fn extract_agent_session_title(val: &Value) -> Option<String> {
    let raw = val
        .get("title")
        .or_else(|| val.get("name"))
        .and_then(Value::as_str)?;
    let clean = sanitize_historical_session_title(raw, 120);
    (!clean.is_empty()).then_some(clean)
}

pub(super) fn resolve_loaded_session_title(
    agent_id: &str,
    meta: &Value,
    requested_title: Option<&str>,
    resolved_sid: &str,
    target_sid: &str,
) -> Option<String> {
    extract_agent_session_title(meta)
        .or_else(|| {
            requested_title
                .map(|raw| sanitize_historical_session_title(raw, 120))
                .filter(|s| !s.is_empty())
        })
        .or_else(|| session_list_cache_lookup_title(agent_id, resolved_sid))
        .or_else(|| {
            (resolved_sid != target_sid)
                .then(|| session_list_cache_lookup_title(agent_id, target_sid))
                .flatten()
        })
}

const SESSION_LIST_INFLIGHT_WAIT_TIMEOUT: Duration = Duration::from_secs(165);

struct SessionListInflightGuard {
    key: SessionListCacheKey,
    tx: tokio::sync::broadcast::Sender<Result<AcpSessionListPage, String>>,
}

impl Drop for SessionListInflightGuard {
    fn drop(&mut self) {
        let mut guard = session_list_inflight_store()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = guard.get(&self.key)
            && existing.same_channel(&self.tx)
        {
            guard.remove(&self.key);
        }
    }
}

pub(super) async fn list_agent_sessions_ephemeral_cached_with<F, Fut>(
    agent_id: &str,
    cwd: Option<&str>,
    cursor: Option<&str>,
    force_refresh: bool,
    wait_timeout: Duration,
    fetch: F,
) -> Result<AcpSessionListPage, String>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<AcpSessionListPage, String>>,
{
    let key = session_list_cache_key(agent_id, cwd, cursor);
    if !force_refresh && let Some(cached) = session_list_cache_get(&key) {
        return Ok(cached);
    }
    let existing_rx = if force_refresh {
        None
    } else {
        let guard = session_list_inflight_store()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.get(&key).map(|tx| tx.subscribe())
    };
    if let Some(mut rx) = existing_rx
        && let Ok(Ok(res)) = tokio::time::timeout(wait_timeout, rx.recv()).await
    {
        return res;
    }
    let (tx, _) = tokio::sync::broadcast::channel(1);
    {
        let mut guard = session_list_inflight_store()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.insert(key.clone(), tx.clone());
    }
    let inflight_guard = SessionListInflightGuard {
        key: key.clone(),
        tx: tx.clone(),
    };
    let res = fetch().await;
    drop(inflight_guard);
    if let Ok(ref page) = res {
        session_list_cache_put(key, page.clone());
    }
    let _ = tx.send(res.clone());
    res
}

pub(crate) async fn list_agent_sessions_ephemeral_cached(
    agent_id: &str,
    cwd: Option<&str>,
    cursor: Option<&str>,
    force_refresh: bool,
) -> Result<AcpSessionListPage, String> {
    list_agent_sessions_ephemeral_cached_with(
        agent_id,
        cwd,
        cursor,
        force_refresh,
        SESSION_LIST_INFLIGHT_WAIT_TIMEOUT,
        || list_agent_sessions_ephemeral(agent_id, cwd, cursor),
    )
    .await
}

pub(crate) async fn list_agent_sessions_ephemeral(
    agent_id: &str,
    cwd: Option<&str>,
    cursor: Option<&str>,
) -> Result<AcpSessionListPage, String> {
    use tokio::io::AsyncWriteExt as _;
    static EPHEMERAL_LIST_SEM: std::sync::OnceLock<tokio::sync::Semaphore> =
        std::sync::OnceLock::new();
    let sem = EPHEMERAL_LIST_SEM.get_or_init(|| tokio::sync::Semaphore::new(2));
    let _permit = tokio::time::timeout(Duration::from_secs(10), sem.acquire())
        .await
        .map_err(|_| "too many concurrent session/list queries; retry shortly".to_string())?
        .map_err(|_| "session/list semaphore closed".to_string())?;
    let descriptor = resolve_agent(agent_id)?;
    let launch_cwd = cwd
        .and_then(|c| resolve_cwd(c).ok())
        .or_else(home_dir)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));

    let mut command = agent_command(&descriptor, &HashMap::new(), &launch_cwd, false)?;
    command.stderr(Stdio::null());
    let mut child = command
        .spawn()
        .map_err(|e| format!("failed to spawn {} for session/list: {e}", descriptor.name))?;
    #[cfg(unix)]
    let _pg_guard = EphemeralProcessGroupGuard {
        pid: child.id().unwrap_or(0),
    };
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "ACP session/list child stdin unavailable".to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "ACP session/list child stdout unavailable".to_string())?;
    let mut lines = BufReader::new(stdout).lines();

    async fn read_rpc_reply(
        lines: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
        target_id: u64,
        timeout: Duration,
    ) -> Result<Value, String> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            if rem.is_zero() {
                return Err("ACP session/list timed out".into());
            }
            let line = tokio::time::timeout(rem, lines.next_line())
                .await
                .map_err(|_| "ACP session/list timed out".to_string())?
                .map_err(|e| format!("read ACP stdout: {e}"))?
                .ok_or_else(|| "ACP agent exited before replying".to_string())?;
            let Ok(obj) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            if obj.get("id").and_then(Value::as_u64) != Some(target_id) {
                continue;
            }
            if let Some(err) = obj.get("error") {
                return Err(super::session::format_acp_rpc_error_message(err));
            }
            return Ok(obj.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    let init_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": 1,
            "clientCapabilities": {},
            "clientInfo": {
                "name": "oh-my-term",
                "version": omt_common::version::CLIENT_BUILD,
            }
        }
    });
    let init_line = format!("{init_req}\n");
    stdin
        .write_all(init_line.as_bytes())
        .await
        .map_err(|e| format!("write ACP initialize: {e}"))?;
    stdin
        .flush()
        .await
        .map_err(|e| format!("flush ACP initialize: {e}"))?;

    let init_timeout = init_timeout_for_command(&descriptor.command);
    let init_res = read_rpc_reply(&mut lines, 1, init_timeout).await;
    let init_val = match init_res {
        Ok(v) => v,
        Err(e) => {
            let _ = child.kill().await;
            return Err(e);
        }
    };
    let agent_caps = init_val
        .get("agentCapabilities")
        .or_else(|| init_val.get("agent_capabilities"));
    let (supports_load, supports_list, supports_fork) = parse_session_capabilities(agent_caps);
    if !supports_list {
        let _ = child.kill().await;
        return Ok(AcpSessionListPage {
            agent_id: descriptor.id,
            sessions: Vec::new(),
            next_cursor: None,
            supports_list: false,
            supports_load,
            supports_fork,
        });
    }

    let mut params = serde_json::Map::new();
    if let Some(c) = cwd.map(str::trim).filter(|s| !s.is_empty()) {
        params.insert("cwd".into(), Value::String(c.to_string()));
    }
    if let Some(cur) = cursor.map(str::trim).filter(|s| !s.is_empty()) {
        params.insert("cursor".into(), Value::String(cur.to_string()));
    }
    let list_req = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "session/list",
        "params": Value::Object(params),
    });
    let list_line = format!("{list_req}\n");
    if let Err(e) = stdin.write_all(list_line.as_bytes()).await {
        let _ = child.kill().await;
        return Err(format!("write ACP session/list: {e}"));
    }
    let _ = stdin.flush().await;

    let list_res = read_rpc_reply(&mut lines, 2, Duration::from_secs(35)).await;
    let _ = child.kill().await;
    let list_val = list_res?;
    let page = parse_acp_session_list_result(
        &descriptor.id,
        &list_val,
        supports_list,
        supports_load,
        supports_fork,
    );
    Ok(finalize_session_list_page(page).await)
}

pub(super) fn claude_config_dir() -> Option<PathBuf> {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".claude")))
}

fn is_safe_claude_session_id(sid: &str) -> bool {
    !sid.is_empty()
        && sid.len() <= 128
        && !sid.contains('/')
        && !sid.contains('\\')
        && !sid.contains("..")
        && sid
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

pub(super) fn find_claude_session_jsonl(projects_dir: &Path, acp_session_id: &str) -> Option<PathBuf> {
    if !is_safe_claude_session_id(acp_session_id) {
        return None;
    }
    let file_name = format!("{acp_session_id}.jsonl");
    let entries = std::fs::read_dir(projects_dir).ok()?;
    for entry in entries.flatten() {
        let proj = entry.path();
        if !proj.is_dir() {
            continue;
        }
        let candidate = proj.join(&file_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

pub(super) fn persist_claude_custom_title_in(projects_dir: &Path, acp_session_id: &str, title: &str) -> bool {
    let clean = title.trim();
    if clean.is_empty() {
        return false;
    }
    let Some(jsonl_path) = find_claude_session_jsonl(projects_dir, acp_session_id) else {
        return false;
    };
    let line = json!({
        "type": "custom-title",
        "customTitle": clean,
        "sessionId": acp_session_id,
    });
    let Ok(serialized) = serde_json::to_string(&line) else {
        return false;
    };
    use std::io::{Read, Seek, SeekFrom, Write};
    let mut needs_leading_nl = false;
    if let Ok(mut rf) = std::fs::File::open(&jsonl_path)
        && let Ok(len) = rf.metadata().map(|m| m.len())
        && len > 0
        && rf.seek(SeekFrom::End(-1)).is_ok()
    {
        let mut last = [0u8; 1];
        if rf.read_exact(&mut last).is_ok() && last[0] != b'\n' {
            needs_leading_nl = true;
        }
    }
    let mut file = match std::fs::OpenOptions::new().append(true).open(&jsonl_path) {
        Ok(f) => f,
        Err(_) => return false,
    };
    let payload = if needs_leading_nl {
        format!("\n{serialized}\n")
    } else {
        format!("{serialized}\n")
    };
    if file.write_all(payload.as_bytes()).is_err() {
        return false;
    }
    let _ = file.flush();

    // If Claude's per-session sidecar directory exists, keep custom-title.json in sync too.
    let sidecar_dir = jsonl_path.with_extension("");
    if sidecar_dir.is_dir() {
        let sidecar_path = sidecar_dir.join("custom-title.json");
        if let Ok(sidecar_json) = serde_json::to_string(&json!({ "customTitle": clean })) {
            let _ = std::fs::write(&sidecar_path, sidecar_json);
        }
    }
    true
}

pub(super) fn persist_claude_custom_title(acp_session_id: &str, title: &str) -> bool {
    let Some(dir) = claude_config_dir() else {
        return false;
    };
    persist_claude_custom_title_in(&dir.join("projects"), acp_session_id, title)
}

fn read_claude_custom_title_from_jsonl(jsonl_path: &Path) -> Option<String> {
    if let Ok(content) = std::fs::read_to_string(jsonl_path) {
        for line in content.lines().rev() {
            if !line.contains("custom-title") {
                continue;
            }
            if let Ok(v) = serde_json::from_str::<Value>(line)
                && v.get("type").and_then(Value::as_str) == Some("custom-title")
                && let Some(t) = v
                    .get("customTitle")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                return Some(t.to_string());
            }
        }
    }
    let sidecar = jsonl_path.with_extension("").join("custom-title.json");
    if let Ok(raw) = std::fs::read_to_string(sidecar)
        && let Ok(v) = serde_json::from_str::<Value>(&raw)
        && let Some(t) = v
            .get("customTitle")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        return Some(t.to_string());
    }
    None
}

pub(super) fn overlay_claude_custom_titles_in(projects_dir: &Path, page: &mut AcpSessionListPage) {
    if omt_common::acp_agents::BuiltinAcpAgent::from_id(&page.agent_id)
        != Some(omt_common::acp_agents::BuiltinAcpAgent::Claude)
        || page.sessions.is_empty()
    {
        return;
    }
    let wanted: std::collections::HashSet<&str> = page
        .sessions
        .iter()
        .map(|s| s.session_id.as_str())
        .filter(|sid| is_safe_claude_session_id(sid))
        .collect();
    if wanted.is_empty() {
        return;
    }
    let mut found: HashMap<String, PathBuf> = HashMap::new();
    if let Ok(entries) = std::fs::read_dir(projects_dir) {
        for entry in entries.flatten() {
            let proj = entry.path();
            if !proj.is_dir() {
                continue;
            }
            for &sid in &wanted {
                if found.contains_key(sid) {
                    continue;
                }
                let p = proj.join(format!("{sid}.jsonl"));
                if p.is_file() {
                    found.insert(sid.to_string(), p);
                }
            }
        }
    }
    for sess in &mut page.sessions {
        if let Some(path) = found.get(&sess.session_id)
            && let Some(custom) = read_claude_custom_title_from_jsonl(path)
        {
            let clean = sanitize_historical_session_title(&custom, 200);
            if !clean.is_empty() {
                sess.title = clean;
            }
        }
    }
}

pub(super) async fn finalize_session_list_page(mut page: AcpSessionListPage) -> AcpSessionListPage {
    if omt_common::acp_agents::BuiltinAcpAgent::from_id(&page.agent_id)
        == Some(omt_common::acp_agents::BuiltinAcpAgent::Claude)
        && !page.sessions.is_empty()
        && let Some(dir) = claude_config_dir()
    {
        let projects_dir = dir.join("projects");
        page = tokio::task::spawn_blocking(move || {
            overlay_claude_custom_titles_in(&projects_dir, &mut page);
            page
        })
        .await
        .unwrap_or_else(|_| AcpSessionListPage {
            agent_id: "claude".into(),
            sessions: Vec::new(),
            next_cursor: None,
            supports_list: true,
            supports_load: true,
            supports_fork: true,
        });
    }
    page
}

fn find_codex_session_jsonl_in(sessions_dir: &Path, acp_session_id: &str) -> Option<PathBuf> {
    if !is_safe_claude_session_id(acp_session_id) || !sessions_dir.is_dir() {
        return None;
    }
    let suffix_dash = format!("-{acp_session_id}.jsonl");
    let exact_name = format!("{acp_session_id}.jsonl");
    let mut stack: Vec<(PathBuf, usize)> = vec![(sessions_dir.to_path_buf(), 0)];
    let mut scanned_dirs = 0usize;
    while let Some((dir, depth)) = stack.pop() {
        if scanned_dirs >= 512 {
            break;
        }
        scanned_dirs += 1;
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut subdirs = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() {
                if let Some(name) = path.file_name().and_then(|s| s.to_str())
                    && (name == exact_name || name.ends_with(&suffix_dash))
                {
                    return Some(path);
                }
            } else if path.is_dir() && depth < 4 {
                subdirs.push(path);
            }
        }
        // Sort ascending before pushing onto LIFO stack so newest YYYY/MM/DD dirs pop first.
        subdirs.sort();
        for sub in subdirs {
            stack.push((sub, depth + 1));
        }
    }
    None
}

fn find_file_in_subdirs(
    root: &Path,
    max_depth: usize,
    predicate: impl Fn(&str) -> bool,
) -> Option<PathBuf> {
    if !root.is_dir() {
        return None;
    }
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    let mut scanned = 0usize;
    while let Some((dir, depth)) = stack.pop() {
        if scanned >= 256 {
            break;
        }
        scanned += 1;
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() {
                if let Some(name) = path.file_name().and_then(|s| s.to_str())
                    && predicate(name)
                {
                    return Some(path);
                }
            } else if path.is_dir() && depth < max_depth {
                stack.push((path, depth + 1));
            }
        }
    }
    None
}

pub(crate) fn find_native_agent_session_file_in(
    home: &Path,
    agent_id: &str,
    acp_session_id: &str,
    claude_dir_override: Option<&Path>,
    codex_dir_override: Option<&Path>,
    pi_dir_override: Option<&Path>,
) -> Option<PathBuf> {
    let sid = acp_session_id.trim();
    if !is_safe_claude_session_id(sid) {
        return None;
    }
    match omt_common::acp_agents::BuiltinAcpAgent::from_id(agent_id) {
        Some(omt_common::acp_agents::BuiltinAcpAgent::Claude) => {
            let base = claude_dir_override
                .map(Path::to_path_buf)
                .unwrap_or_else(|| home.join(".claude"));
            find_claude_session_jsonl(&base.join("projects"), sid)
        }
        Some(omt_common::acp_agents::BuiltinAcpAgent::Codex) => {
            let base = codex_dir_override
                .map(Path::to_path_buf)
                .unwrap_or_else(|| home.join(".codex"));
            find_codex_session_jsonl_in(&base.join("sessions"), sid)
        }
        Some(omt_common::acp_agents::BuiltinAcpAgent::Pi) => {
            let base = pi_dir_override
                .map(Path::to_path_buf)
                .unwrap_or_else(|| home.join(".pi").join("agent"));
            find_file_in_subdirs(&base.join("sessions"), 2, |name| {
                name.ends_with(".jsonl") && name.contains(sid)
            })
        }
        Some(omt_common::acp_agents::BuiltinAcpAgent::Antigravity) => {
            for root in [
                home.join(".gemini").join("antigravity-cli").join("brain"),
                home.join(".gemini").join("antigravity").join("brain"),
            ] {
                let transcript = root
                    .join(sid)
                    .join(".system_generated")
                    .join("logs")
                    .join("transcript_full.jsonl");
                if transcript.is_file() {
                    return Some(transcript);
                }
                let fallback = root
                    .join(sid)
                    .join(".system_generated")
                    .join("logs")
                    .join("transcript.jsonl");
                if fallback.is_file() {
                    return Some(fallback);
                }
            }
            None
        }
        Some(omt_common::acp_agents::BuiltinAcpAgent::OpenCode) => {
            let oc_dir = home.join(".local").join("share").join("opencode");
            let json_name = format!("{sid}.json");
            let prefixed_name = format!("ses_{sid}.json");
            if let Some(found) = find_file_in_subdirs(&oc_dir.join("storage").join("session"), 3, |name| {
                name == json_name || name == prefixed_name
            }) {
                return Some(found);
            }
            let db = oc_dir.join("opencode.db");
            db.is_file().then_some(db)
        }
        Some(omt_common::acp_agents::BuiltinAcpAgent::Qoder) => {
            let exact = format!("{sid}.jsonl");
            find_file_in_subdirs(&home.join(".qoder").join("projects"), 2, |name| name == exact)
        }
        None => None,
    }
}

pub(crate) fn find_native_agent_session_file(agent_id: &str, acp_session_id: &str) -> Option<PathBuf> {
    let home = home_dir()?;
    let claude_dir = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let codex_dir = std::env::var_os("CODEX_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let pi_dir = std::env::var_os("PI_CODING_AGENT_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    find_native_agent_session_file_in(
        &home,
        agent_id,
        acp_session_id,
        claude_dir.as_deref(),
        codex_dir.as_deref(),
        pi_dir.as_deref(),
    )
}

#[cfg(test)]
mod handoff_path_tests {
    use super::*;

    #[test]
    fn resolves_native_session_files_for_claude_codex_pi_and_antigravity() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();

        let claude_file = home.join(".claude/projects/-tmp-app/11111111-2222-3333-4444-555555555555.jsonl");
        std::fs::create_dir_all(claude_file.parent().unwrap()).unwrap();
        std::fs::write(&claude_file, "{}\n").unwrap();
        assert_eq!(
            find_native_agent_session_file_in(home, "claude", "11111111-2222-3333-4444-555555555555", None, None, None),
            Some(claude_file)
        );

        let codex_file = home.join(".codex/sessions/2026/12/31/rollout-2026-12-31T10-00-00-01a25ebf-f123-7143-b3cc-4c6ba001645e.jsonl");
        std::fs::create_dir_all(codex_file.parent().unwrap()).unwrap();
        std::fs::write(&codex_file, "{}\n").unwrap();
        assert_eq!(
            find_native_agent_session_file_in(home, "codex", "01a25ebf-f123-7143-b3cc-4c6ba001645e", None, None, None),
            Some(codex_file)
        );

        let pi_file = home.join(".pi/agent/sessions/--tmp-app--/2026-12-31T10-00-00_pi-sess-99.jsonl");
        std::fs::create_dir_all(pi_file.parent().unwrap()).unwrap();
        std::fs::write(&pi_file, "{}\n").unwrap();
        assert_eq!(
            find_native_agent_session_file_in(home, "pi", "pi-sess-99", None, None, None),
            Some(pi_file)
        );

        let agy_file = home.join(".gemini/antigravity-cli/brain/agy-conv-1/.system_generated/logs/transcript_full.jsonl");
        std::fs::create_dir_all(agy_file.parent().unwrap()).unwrap();
        std::fs::write(&agy_file, "{}\n").unwrap();
        assert_eq!(
            find_native_agent_session_file_in(home, "antigravity", "agy-conv-1", None, None, None),
            Some(agy_file)
        );

        // Path traversal must be rejected.
        assert_eq!(
            find_native_agent_session_file_in(home, "claude", "../secret", None, None, None),
            None
        );
    }
}

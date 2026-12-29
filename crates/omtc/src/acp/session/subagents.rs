use super::*;
use rusqlite::{Connection, OpenFlags};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};

impl AcpSession {
    pub(super) async fn list_subagents(
        &self,
        sid: &str,
        child: Option<String>,
    ) -> Option<Vec<Value>> {
        let generation = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.deleted || st.acp_session_id.as_deref() != Some(sid) || sid.is_empty() {
                return None;
            }
            if self.agent_id == "codex"
                || (self.agent_id == "claude" && st.subagents.iter().any(|row| row["root"] == sid))
            {
                return Some(
                    st.subagents
                        .iter()
                        .filter(|row| row["root"] == sid)
                        .map(|row| {
                            let mut result = row.clone();
                            if child.as_deref() != row["id"].as_str() {
                                result["messages"] = Value::Null;
                            }
                            result
                        })
                        .collect(),
                );
            }
            st.child_gen
        };
        let agent = self.agent_id.clone();
        let agy = match self.agent_id.as_str() {
            "antigravity" => true,
            "opencode" | "claude" | "qoder" => false,
            _ => return None,
        };
        let parent = sid.to_owned();
        let rows = tokio::task::spawn_blocking(move || {
            let home = std::env::home_dir()?;
            if agent == "claude" || agent == "qoder" {
                let base = if agent == "claude" {
                    session_list::claude_config_dir()?
                } else {
                    home.join(".qoder")
                };
                return project_children(&base.join("projects"), &parent, child.as_deref());
            }
            let db_path = if agy {
                home.join(".gemini/antigravity-cli/conversation_summaries.db")
            } else {
                std::env::var_os("XDG_DATA_HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join(".local/share"))
                    .join("opencode/opencode.db")
            };
            let db =
                Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
            db.busy_timeout(Duration::from_millis(200)).ok()?;
            read_children(&db, db_path.parent()?, agy, &parent, child.as_deref()).ok()
        })
        .await
        .ok()?;
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.child_gen != generation || st.deleted || st.acp_session_id.as_deref() != Some(sid) {
            return None;
        }
        rows
    }
}

// Never open a path supplied by a viewer. Only IDs selected by the agent's
// parent relation are eligible, including on repeated detail requests.
fn read_children(
    db: &Connection,
    dir: &Path,
    agy: bool,
    parent: &str,
    child: Option<&str>,
) -> rusqlite::Result<Vec<Value>> {
    let sql = if agy {
        "SELECT conversation_id, coalesce(nullif(title,''), agent_name,''),
         CASE WHEN killed THEN 'stopped' WHEN not_fully_idle THEN 'running'
         WHEN status='CASCADE_RUN_STATUS_IDLE' THEN 'idle'
         WHEN status='CASCADE_RUN_STATUS_RUNNING' THEN 'running' ELSE 'unknown' END,
         coalesce(unixepoch(substr(last_modified_time,1,19))*1000,0)
         FROM conversation_summaries WHERE parent_conversation_id=? ORDER BY last_modified_time DESC LIMIT 100"
    } else {
        "SELECT id,title,'unknown',time_updated FROM session WHERE parent_id=? AND time_archived IS NULL ORDER BY time_updated DESC LIMIT 100"
    };
    let mut stmt = db.prepare(sql)?;
    let mut rows = Vec::new();
    let mut query = stmt.query([parent])?;
    while let Some(row) = query.next()? {
        let id: String = row.get(0)?;
        if agy && !valid_uuid(&id)
            || !agy
                && !(id.starts_with("ses_")
                    && id.len() < 128
                    && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'))
        {
            continue;
        }
        let mut item = json!({"id":id, "description":truncate_str(&row.get::<_,String>(1)?,256),
            "state":row.get::<_,String>(2)?, "ts":row.get::<_,i64>(3)?});
        if child == Some(&id) {
            item["messages"] = if agy {
                agy_messages(dir, &id, parent).unwrap_or(Value::Null)
            } else {
                opencode_messages(db, &id)?
            };
        }
        rows.push(item);
    }
    if agy {
        agy_roles(dir, parent, &mut rows);
    }
    Ok(rows)
}

fn valid_uuid(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}

fn read_tail(dir: &Path, relative: &Path, max: u64) -> Option<Vec<u8>> {
    let path = dir.join(relative);
    if path.canonicalize().ok()? != dir.canonicalize().ok()?.join(relative) {
        return None;
    }
    let mut f = std::fs::File::open(path).ok()?;
    let meta = f.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let start = meta.len().saturating_sub(max);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    f.take(max).read_to_end(&mut buf).ok()?;
    if start > 0 {
        let first = buf.iter().position(|b| *b == b'\n')?;
        buf.drain(..=first);
    }
    Some(buf)
}

// Role names are available in manage_subagents responses. Use them only
// as labels for IDs already verified through parent_conversation_id.
fn agy_roles(dir: &Path, parent: &str, rows: &mut [Value]) {
    if rows.is_empty() || !valid_uuid(parent) {
        return;
    }
    let file = Path::new("brain")
        .join(parent)
        .join(".system_generated/logs/transcript.jsonl");
    let Some(buf) = read_tail(dir, &file, 2 * 1024 * 1024) else {
        return;
    };
    for line in buf.split(|b| *b == b'\n').rev() {
        let marker = "active subagent(s):";
        if !line.windows(marker.len()).any(|s| s == marker.as_bytes()) {
            continue;
        }
        let Ok(event) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        if event["type"] != "GENERIC" {
            continue;
        }
        let Some((_, data)) = event["content"].as_str().and_then(|s| s.split_once(marker)) else {
            continue;
        };
        let Some(Ok(list)) = serde_json::Deserializer::from_str(data)
            .into_iter::<Vec<Value>>()
            .next()
        else {
            continue;
        };
        for child in list {
            if let Some(role) = child["role"].as_str().filter(|s| !s.is_empty())
                && let Some(row) = rows
                    .iter_mut()
                    .find(|r| r["id"] == child["conversationId"] && r["role"].is_null())
            {
                row["role"] = json!(truncate_str(role, 256));
            }
        }
        if rows.iter().all(|r| !r["role"].is_null()) {
            break;
        }
    }
}

fn infer_subagent_tool_kind(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    if lower.contains("bash") || lower.contains("exec") || lower.contains("command") || lower.contains("shell") {
        "execute"
    } else if lower.contains("write") || lower.contains("edit") || lower.contains("patch") || lower.contains("replace") {
        "edit"
    } else if lower.contains("grep") || lower.contains("search") || lower.contains("glob") || lower.contains("find") {
        "search"
    } else if lower.contains("read") || lower.contains("view") || lower.contains("list") {
        "read"
    } else {
        "other"
    }
}

fn subagent_tool_title(name: &str, input: Option<&Value>) -> String {
    if let Some(obj) = input.and_then(Value::as_object) {
        for key in ["description", "toolSummary", "command", "CommandLine", "file_path", "path", "Path", "pattern", "query"] {
            if let Some(s) = obj.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                let first_line = s.lines().next().unwrap_or(s).trim();
                if !first_line.is_empty() {
                    return truncate_str(first_line, 240);
                }
            }
        }
    }
    truncate_str(name, 240)
}

fn extract_tool_result_text(content: &Value) -> Option<String> {
    if let Some(s) = content.as_str() {
        let trimmed = s.trim();
        return (!trimmed.is_empty()).then(|| truncate_str(trimmed, 2048));
    }
    if let Some(arr) = content.as_array() {
        let mut parts = Vec::new();
        for item in arr {
            if let Some(s) = item.get("text").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                parts.push(s);
            }
        }
        if !parts.is_empty() {
            return Some(truncate_str(&parts.join("\n"), 2048));
        }
    }
    None
}

fn parse_event_ts_ms(event: &Value) -> Option<u64> {
    event
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(crate::acp_history_replay::parse_rfc3339_ms)
}

const MAX_SUBAGENT_LOG_SCAN_BYTES: u64 = 32 * 1024 * 1024;
const MAX_SUBAGENT_HEAD_SCAN_BYTES: u64 = 128 * 1024;
const MAX_SUBAGENT_MESSAGES: usize = 200;

fn push_subagent_msg(
    messages: &mut VecDeque<Value>,
    first_user: &mut Option<Value>,
    first_user_evicted: &mut bool,
    msg: Value,
    is_user_text: bool,
) {
    if is_user_text && first_user.is_none() {
        *first_user = Some(msg.clone());
    }
    messages.push_back(msg);
    if messages.len() > MAX_SUBAGENT_MESSAGES {
        if let Some(dropped) = messages.pop_front()
            && first_user.as_ref() == Some(&dropped)
        {
            *first_user_evicted = true;
        }
    }
}

fn append_project_child_event(
    line: &[u8],
    parent: &str,
    id: &str,
    first_user: &mut Option<Value>,
    first_user_evicted: &mut bool,
    messages: &mut VecDeque<Value>,
) {
    let Ok(event) = serde_json::from_slice::<Value>(line) else {
        return;
    };
    if event["sessionId"] != parent || event["agentId"] != id || event["isMeta"] == true {
        return;
    }
    let Some(role @ ("user" | "assistant")) = event["type"].as_str() else {
        return;
    };
    let ts_ms = parse_event_ts_ms(&event);
    let content = &event["message"]["content"];
    if let Some(text) = content.as_str() {
        let mut msg = json!({"role":role,"text":truncate_str(text,4096)});
        if let Some(ts) = ts_ms {
            msg["ts"] = json!(ts);
        }
        push_subagent_msg(messages, first_user, first_user_evicted, msg, role == "user");
    }
    for block in content.as_array().into_iter().flatten() {
        if block["type"] == "text"
            && let Some(text) = block["text"].as_str()
        {
            let mut msg = json!({"role":role,"text":truncate_str(text,4096)});
            if let Some(ts) = ts_ms {
                msg["ts"] = json!(ts);
            }
            push_subagent_msg(messages, first_user, first_user_evicted, msg, role == "user");
        } else if block["type"] == "tool_use"
            && let Some(tool) = block["name"].as_str()
        {
            let mut msg = json!({
                "role": "tool",
                "text": truncate_str(tool, 128),
                "title": subagent_tool_title(tool, block.get("input")),
                "kind": infer_subagent_tool_kind(tool),
                "status": "in_progress",
            });
            if let Some(tid) = block
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                msg["tool_call_id"] = json!(truncate_str(tid, 128));
            }
            if let Some(input) = block.get("input").filter(|v| !v.is_null()) {
                msg["raw_input"] = truncate_json_value(Some(input));
            }
            if let Some(ts) = ts_ms {
                msg["ts"] = json!(ts);
            }
            push_subagent_msg(messages, first_user, first_user_evicted, msg, false);
        } else if block["type"] == "tool_result"
            && let Some(tid) = block
                .get("tool_use_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            && let Some(existing) = messages
                .iter_mut()
                .rev()
                .find(|m| m["role"] == "tool" && m["tool_call_id"].as_str() == Some(tid))
        {
            let is_err = block
                .get("is_error")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            existing["status"] = json!(if is_err { "failed" } else { "completed" });
            if let Some(out) = block.get("content").and_then(extract_tool_result_text) {
                existing["raw_output"] = json!(out);
            }
        }
    }
}

fn read_project_child_messages(
    dir: &Path,
    relative: &Path,
    parent: &str,
    id: &str,
) -> Option<Vec<Value>> {
    let path = dir.join(relative);
    if path.canonicalize().ok()? != dir.canonicalize().ok()?.join(relative) {
        return None;
    }
    let mut f = std::fs::File::open(path).ok()?;
    let meta = f.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let file_len = meta.len();
    let mut first_user: Option<Value> = None;
    let mut first_user_evicted = false;
    let mut messages: VecDeque<Value> = VecDeque::new();
    let mut line_buf = Vec::new();

    if file_len > MAX_SUBAGENT_LOG_SCAN_BYTES {
        // File exceeds scan cap: read the head first so the initial task prompt
        // is preserved, then scan the tail window for recent activity.
        let mut head_reader = BufReader::new(f.try_clone().ok()?.take(MAX_SUBAGENT_HEAD_SCAN_BYTES));
        while first_user.is_none() {
            line_buf.clear();
            let Ok(n) = head_reader.read_until(b'\n', &mut line_buf) else {
                break;
            };
            if n == 0 {
                break;
            }
            let mut head_dummy = VecDeque::new();
            let mut head_evicted = false;
            append_project_child_event(
                &line_buf,
                parent,
                id,
                &mut first_user,
                &mut head_evicted,
                &mut head_dummy,
            );
        }
        first_user_evicted = first_user.is_some();
        let start = file_len.saturating_sub(MAX_SUBAGENT_LOG_SCAN_BYTES);
        f.seek(SeekFrom::Start(start)).ok()?;
        let mut tail_reader = BufReader::new(f.take(MAX_SUBAGENT_LOG_SCAN_BYTES));
        // Skip the partial first line after seeking into the middle of the file.
        line_buf.clear();
        let _ = tail_reader.read_until(b'\n', &mut line_buf);
        loop {
            line_buf.clear();
            let Ok(n) = tail_reader.read_until(b'\n', &mut line_buf) else {
                break;
            };
            if n == 0 {
                break;
            }
            let mut ignored_first = first_user.clone();
            append_project_child_event(
                &line_buf,
                parent,
                id,
                &mut ignored_first,
                &mut first_user_evicted,
                &mut messages,
            );
        }
    } else {
        let mut reader = BufReader::new(f);
        loop {
            line_buf.clear();
            let Ok(n) = reader.read_until(b'\n', &mut line_buf) else {
                break;
            };
            if n == 0 {
                break;
            }
            append_project_child_event(
                &line_buf,
                parent,
                id,
                &mut first_user,
                &mut first_user_evicted,
                &mut messages,
            );
        }
    }

    if first_user_evicted
        && let Some(prompt) = first_user
        && messages.front() != Some(&prompt)
    {
        if messages.len() >= MAX_SUBAGENT_MESSAGES {
            messages.pop_front();
        }
        messages.push_front(prompt);
    }
    Some(messages.into_iter().collect())
}

// Claude and Qoder both store agents under <project>/<session>/subagents.
fn project_children(projects: &Path, parent: &str, child: Option<&str>) -> Option<Vec<Value>> {
    let Some(log) = session_list::find_claude_session_jsonl(&projects, parent) else {
        return Some(vec![]);
    };
    let dir = log
        .strip_prefix(&projects)
        .ok()?
        .with_extension("")
        .join("subagents");
    let mut rows = Vec::new();
    let Ok(entries) = std::fs::read_dir(projects.join(&dir)) else {
        return Some(rows);
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(id) = name
            .to_str()
            .and_then(|s| s.strip_prefix("agent-"))
            .and_then(|s| s.strip_suffix(".meta.json"))
        else {
            continue;
        };
        if id.is_empty()
            || id.len() > 128
            || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            continue;
        }
        let Some(meta) = read_tail(&projects, &dir.join(&name), 65536)
            .and_then(|data| serde_json::from_slice::<Value>(&data).ok())
        else {
            continue;
        };
        let mut row = json!({"id":id,"kind":"child","state":"unknown","description":truncate_str(meta["description"].as_str().or_else(||meta["agentType"].as_str()).unwrap_or(""),256),
            "tool_call_id":meta["toolUseId"]});
        let jsonl_path = projects.join(&dir).join(format!("agent-{id}.jsonl"));
        if let Ok(mtime) = std::fs::metadata(&jsonl_path)
            .or_else(|_| std::fs::metadata(projects.join(&dir).join(&name)))
            .and_then(|m| m.modified())
            && let Ok(dur) = mtime.duration_since(std::time::UNIX_EPOCH)
        {
            row["ts"] = json!(dur.as_millis() as i64);
        }
        if meta["teamName"].as_str().is_some_and(|s| !s.is_empty())
            && let Some(name) = meta["invocationName"].as_str().filter(|s| {
                !s.is_empty()
                    && s.len() <= 128
                    && s.bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
            })
        {
            row["teammate"] = json!(name);
        }
        if child == Some(id)
            && let Some(messages) = read_project_child_messages(
                &projects,
                &dir.join(format!("agent-{id}.jsonl")),
                parent,
                id,
            )
        {
            row["messages"] = json!(messages);
        }
        rows.push(row);
        if rows.len() == 100 {
            break;
        }
    }
    // SendMessage targets a teammate by name. Never target ambiguous names.
    let mut seen = HashSet::new();
    let mut ambiguous = HashSet::new();
    for name in rows.iter().filter_map(|r| r["teammate"].as_str()) {
        if !seen.insert(name) {
            ambiguous.insert(name.to_string());
        }
    }
    for row in &mut rows {
        if row["teammate"]
            .as_str()
            .is_some_and(|s| ambiguous.contains(s))
        {
            row["teammate"] = Value::Null;
        }
    }
    Some(rows)
}

// Antigravity stores individual arguments as JSON strings. Its transcript
// may truncate the encoded message before the closing quote.
fn agy_arg(value: &Value) -> String {
    let text = value.as_str().unwrap_or("");
    if !text.starts_with('"') {
        return text.to_owned();
    }
    serde_json::from_str::<String>(text)
        .or_else(|_| serde_json::from_str::<String>(&format!("{text}\"")))
        .unwrap_or_else(|_| text.to_owned())
}

fn agy_messages(dir: &Path, id: &str, parent: &str) -> Option<Value> {
    let path = Path::new("brain")
        .join(id)
        .join(".system_generated/logs/transcript.jsonl");
    let buf = read_tail(dir, &path, 1024 * 1024)?;
    let mut messages = VecDeque::new();
    for line in buf.split(|c| *c == b'\n') {
        let Ok(event) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        let mut add = |role: &str, text: &str| {
            if !text.is_empty() {
                messages.push_back(json!({"role":role,"text":truncate_str(text,3072)}));
                if messages.len() > 60 {
                    messages.pop_front();
                }
            }
        };
        let content = event["content"].as_str().unwrap_or("");
        match event["type"].as_str() {
            Some("USER_INPUT") => {
                if let Some((_, rest)) = content.split_once("<USER_REQUEST>") {
                    if let Some((text, _)) = rest.split_once("</USER_REQUEST>") {
                        add("user", text.trim());
                    }
                }
            }
            Some("PLANNER_RESPONSE") => {
                add("assistant", content);
                for call in event["tool_calls"].as_array().into_iter().flatten() {
                    let args = &call["args"];
                    if call["name"] == "send_message" && agy_arg(&args["Recipient"]) == parent {
                        add("assistant", &agy_arg(&args["Message"]));
                    } else if let Some(name) = call["name"].as_str() {
                        let detail =
                            agy_arg(args.get("toolSummary").unwrap_or(&args["CommandLine"]));
                        add("tool", &format!("{name} {detail}"));
                    }
                }
            }
            _ => {}
        }
    }
    Some(json!(messages))
}

fn opencode_messages(db: &Connection, id: &str) -> rusqlite::Result<Value> {
    let mut stmt=db.prepare("SELECT json_extract(m.data,'$.role'), json_extract(p.data,'$.type'),
        coalesce(json_extract(p.data,'$.text'),json_extract(p.data,'$.tool'),'')
        FROM part p JOIN message m ON p.message_id=m.id AND p.session_id=m.session_id
        WHERE p.session_id=? AND json_extract(p.data,'$.type') IN ('text','tool')
        AND coalesce(json_extract(p.data,'$.synthetic'),0)=0 AND json_extract(m.data,'$.role') IN ('user','assistant')
        ORDER BY p.time_created DESC, p.id DESC LIMIT 60")?;
    let mut messages = stmt
        .query_map([id], |row| {
            let role = if row.get::<_, String>(1)? == "tool" {
                "tool".to_string()
            } else {
                row.get(0)?
            };
            Ok(json!({"role":role,"text":truncate_str(&row.get::<_,String>(2)?,3072)}))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    messages.reverse();
    Ok(json!(messages))
}

impl SessionState {
    // AIR routes child chunks on the same pipe as the parent. Consume them
    // before normal chat, cursor and tool handling, even after eviction.
    pub(super) fn route_subagent(&mut self, params: &Value, update: &Value, kind: &str) -> bool {
        let Some(target) = params["sessionId"].as_str() else {
            return false;
        };
        let root = self.acp_session_id.as_deref().unwrap_or("");
        let recipient = self.subagents.iter().position(|r| r["id"] == target);
        // A fork/load replays the incoming session before installing its ID.
        if !root.is_empty()
            && target != root
            && recipient.is_none()
            && !self.replaying_history
            && !self.suppress_replay_updates
        {
            return true;
        }
        if matches!(kind, "subagent_spawned" | "subagent_state_update") {
            let Some(id) = update["subagentSessionId"]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 256 && *s != root)
            else {
                return true;
            };
            if kind == "subagent_spawned" {
                let owner = recipient
                    .and_then(|i| self.subagents[i]["root"].as_str())
                    .unwrap_or(target)
                    .to_owned();
                if id == owner || id == target {
                    return true;
                }
                self.subagents.retain(|r| r["id"] != id);
                self.subagents.push_front(json!({"id":id,"parent":target,"root":owner,"ts":now_ms(),"state":"running",
                    "description":truncate_str(update["name"].as_str().unwrap_or(id),128),
                    "messages":[{"role":"user","text":truncate_str(update["task"].as_str().unwrap_or(""),3072)}]}));
                if self.subagents.len() > 100 {
                    self.subagents.pop_back();
                }
            } else if let Some(row) = self
                .subagents
                .iter_mut()
                .find(|r| r["id"] == id && r["parent"] == target)
            {
                row["state"] = json!(truncate_str(
                    update["state"].as_str().unwrap_or("unknown"),
                    32
                ));
            }
            return true;
        }
        let Some(i) = recipient else { return false };
        let (role, text) = match kind {
            "agent_message_chunk" => ("assistant", update["content"]["text"].as_str()),
            "user_message_chunk" => ("user", update["content"]["text"].as_str()),
            "session_message" => (
                if update["senderSessionId"] == target {
                    "assistant"
                } else {
                    "user"
                },
                update["content"]
                    .as_array()
                    .and_then(|parts| parts.iter().find_map(|p| p["text"].as_str())),
            ),
            "tool_call" => ("tool", update["title"].as_str()),
            _ => return true,
        };
        if let Some(text) = text
            && let Some(messages) = self.subagents[i]["messages"].as_array_mut()
        {
            if kind.ends_with("_chunk")
                && let Some(last) = messages.last_mut().filter(|m| m["role"] == role)
                && let Some(prev) = last["text"].as_str()
                && prev.len() + text.len() <= 3072
            {
                last["text"] = json!(format!("{prev}{text}"));
            } else {
                messages.push(json!({"role":role,"text":truncate_str(text,3072)}));
                if messages.len() > 60 {
                    messages.remove(0);
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_direct_children_and_public_messages() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE conversation_summaries(conversation_id,title,agent_name,killed,not_fully_idle,status,last_modified_time,parent_conversation_id);
        INSERT INTO conversation_summaries VALUES ('00000000-0000-0000-0000-000000000001','','worker',0,0,'CASCADE_RUN_STATUS_IDLE',NULL,'root'), ('../../etc','','',0,0,'',NULL,'root'),
        ('00000000-0000-0000-0000-000000000002','','',0,0,'',NULL,'other');").unwrap();
        let id = "00000000-0000-0000-0000-000000000001";
        let dir =
            std::env::temp_dir().join(format!("omt-child-{}-{}", std::process::id(), now_ms()));
        let logs = dir.join("brain").join(id).join(".system_generated/logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(logs.join("transcript.jsonl"),r#"{"type":"SYSTEM_MESSAGE","content":"private"}
{"type":"PLANNER_RESPONSE","thinking":"private","content":"done","tool_calls":[{"name":"send_message","args":{"Message":"\"report\"","Recipient":"\"root\""}}]}"#).unwrap();
        let rows = read_children(&db, &dir, true, "root", Some(id)).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["state"], "idle");
        assert_eq!(
            rows[0]["messages"],
            json!([{"role":"assistant","text":"done"},{"role":"assistant","text":"report"}])
        );
        assert!(
            read_children(&db, &dir, true, "other", Some(id)).unwrap()[0]["messages"].is_null()
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn agy_decodes_clipped_args() {
        assert_eq!(agy_arg(&json!(r#""one\ntwo..."#)), "one\ntwo...");
        assert_eq!(agy_arg(&json!("plain")), "plain");
    }

    #[test]
    fn roles_come_from_matching_ids_only() {
        let parent = "00000000-0000-0000-0000-000000000001";
        let dir =
            std::env::temp_dir().join(format!("omt-role-{}-{}", std::process::id(), now_ms()));
        let logs = dir
            .join("brain")
            .join(parent)
            .join(".system_generated/logs");
        std::fs::create_dir_all(&logs).unwrap();
        let event = json!({"type":"GENERIC","content":"You have 1 active subagent(s):\n[{\"conversationId\":\"x\",\"role\":\"Audit\"}]"});
        std::fs::write(logs.join("transcript.jsonl"), event.to_string()).unwrap();
        let mut rows = vec![json!({"id":"x"}), json!({"id":"y"})];
        agy_roles(&dir, parent, &mut rows);
        assert_eq!(rows[0]["role"], "Audit");
        assert!(rows[1]["role"].is_null());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn project_child_uses_only_unique_team_names_and_matching_transcript() {
        let dir =
            std::env::temp_dir().join(format!("omt-project-{}-{}", std::process::id(), now_ms()));
        let logs = dir.join("repo/root/subagents");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(dir.join("repo/root.jsonl"), "").unwrap();
        let meta = r#"{"teamName":"team","invocationName":"reviewer","description":"audit"}"#;
        std::fs::write(logs.join("agent-a.meta.json"), meta).unwrap();
        std::fs::write(logs.join("agent-a.jsonl"),r#"{"sessionId":"other","agentId":"a","type":"assistant","message":{"content":"private"}}
{"sessionId":"root","agentId":"a","type":"assistant","message":{"content":[{"type":"thinking","thinking":"private"},{"type":"text","text":"done"}]}}"#).unwrap();
        let rows = project_children(&dir, "root", Some("a")).unwrap();
        assert_eq!(rows[0]["teammate"], "reviewer");
        assert_eq!(
            rows[0]["messages"],
            json!([{"role":"assistant","text":"done"}])
        );
        std::fs::write(logs.join("agent-b.meta.json"), meta).unwrap();
        assert!(
            project_children(&dir, "root", None)
                .unwrap()
                .iter()
                .all(|r| r["teammate"].is_null())
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn project_child_enriches_tool_calls_with_input_status_and_output() {
        let dir =
            std::env::temp_dir().join(format!("omt-project-tools-{}-{}", std::process::id(), now_ms()));
        let logs = dir.join("repo/root/subagents");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(dir.join("repo/root.jsonl"), "").unwrap();
        std::fs::write(logs.join("agent-a.meta.json"), r#"{"description":"verify"}"#).unwrap();
        std::fs::write(
            logs.join("agent-a.jsonl"),
            concat!(
                r#"{"sessionId":"root","agentId":"a","type":"assistant","timestamp":"2026-12-23T17:41:00.000Z","message":{"content":[{"type":"tool_use","id":"tu-1","name":"Bash","input":{"command":"npm test","description":"Run unit tests"}}]}}"#, "\n",
                r#"{"sessionId":"root","agentId":"a","type":"user","timestamp":"2026-12-23T17:41:01.000Z","message":{"content":[{"type":"tool_result","tool_use_id":"tu-1","is_error":false,"content":"all 10 passed"}]}}"#, "\n",
                r#"{"sessionId":"root","agentId":"a","type":"assistant","timestamp":"2026-12-23T17:41:02.000Z","message":{"content":[{"type":"tool_use","id":"tu-2","name":"Bash","input":{"command":"false"}}]}}"#, "\n",
                r#"{"sessionId":"root","agentId":"a","type":"user","timestamp":"2026-12-23T17:41:03.000Z","message":{"content":[{"type":"tool_result","tool_use_id":"tu-2","is_error":true,"content":"exit 1"}]}}"#, "\n",
            ),
        )
        .unwrap();
        let rows = project_children(&dir, "root", Some("a")).unwrap();
        assert!(rows[0]["ts"].as_i64().unwrap_or(0) > 0);
        let msgs = rows[0]["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0]["role"], "tool");
        assert_eq!(msgs[0]["text"], "Bash");
        assert_eq!(msgs[0]["title"], "Run unit tests");
        assert_eq!(msgs[0]["kind"], "execute");
        assert_eq!(msgs[0]["status"], "completed");
        assert_eq!(msgs[0]["raw_output"], "all 10 passed");
        assert_eq!(msgs[1]["status"], "failed");
        assert_eq!(msgs[1]["raw_output"], "exit 1");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn project_child_preserves_initial_prompt_past_one_mib_and_message_cap() {
        let dir = std::env::temp_dir().join(format!(
            "omt-project-large-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let logs = dir.join("repo/root/subagents");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(dir.join("repo/root.jsonl"), "").unwrap();
        std::fs::write(logs.join("agent-big.meta.json"), r#"{"description":"big"}"#).unwrap();

        let mut content = String::new();
        // Line 0: initial user task prompt.
        content.push_str(
            r#"{"sessionId":"root","agentId":"big","type":"user","timestamp":"2026-12-24T17:52:52.000Z","message":{"content":"Initial subagent task prompt"}}"#,
        );
        content.push('\n');
        // >1.2 MiB of non-chat api-request-blob lines (the exact bloat Claude Code writes).
        let pad = "x".repeat(64 * 1024);
        for _ in 0..20 {
            content.push_str(&format!(
                r#"{{"sessionId":"root","agentId":"big","type":"api-request-blob","blob":"{pad}"}}"#
            ));
            content.push('\n');
        }
        // >200 tool calls to verify ring buffer keeps both initial prompt and latest tools.
        for i in 0..210 {
            content.push_str(&format!(
                r#"{{"sessionId":"root","agentId":"big","type":"assistant","message":{{"content":[{{"type":"tool_use","id":"tu-{i}","name":"Bash","input":{{"command":"echo {i}","description":"Step {i}"}}}}]}}}}"#
            ));
            content.push('\n');
            content.push_str(&format!(
                r#"{{"sessionId":"root","agentId":"big","type":"user","message":{{"content":[{{"type":"tool_result","tool_use_id":"tu-{i}","is_error":false,"content":"ok {i}"}}]}}}}"#
            ));
            content.push('\n');
        }
        std::fs::write(logs.join("agent-big.jsonl"), content).unwrap();

        let rows = project_children(&dir, "root", Some("big")).unwrap();
        let msgs = rows[0]["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), MAX_SUBAGENT_MESSAGES);
        assert_eq!(msgs[0]["role"], "user");
        assert_eq!(msgs[0]["text"], "Initial subagent task prompt");
        let last = msgs.last().unwrap();
        assert_eq!(last["role"], "tool");
        assert_eq!(last["title"], "Step 209");
        assert_eq!(last["status"], "completed");
        assert_eq!(last["raw_output"], "ok 209");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn opencode_scopes_parts_and_excludes_reasoning() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(r#"CREATE TABLE session(id,title,time_updated,parent_id,time_archived);
        CREATE TABLE message(id,session_id,data);
        CREATE TABLE part(id,session_id,message_id,data,time_created);
        INSERT INTO session VALUES ('ses_1','Audit',1,'root',null), ('ses_2','Private',1,'other',null);
        INSERT INTO message VALUES ('m','ses_1','{"role":"assistant"}');
        INSERT INTO part VALUES (1,'ses_1','m','{"type":"reasoning","text":"private"}',1),
        (2,'ses_1','m','{"type":"tool","tool":"bash"}',2),
        (3,'ses_1','m','{"type":"text","text":"done"}',3);"#).unwrap();
        let rows = read_children(&db, Path::new("."), false, "root", Some("ses_1")).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0]["messages"],
            json!([{"role":"tool","text":"bash"},{"role":"assistant","text":"done"}])
        );
    }

    #[test]
    fn route_child_without_touching_parent() {
        let mut st = SessionState {
            acp_session_id: Some("parent".into()),
            ..Default::default()
        };
        let parent = json!({"sessionId":"parent"});
        let child = json!({"sessionId":"child"});
        assert!(st.route_subagent(
            &parent,
            &json!({"subagentSessionId":"child","task":"test"}),
            "subagent_spawned"
        ));
        for s in ["hi", "!"] {
            assert!(st.route_subagent(
                &child,
                &json!({"content":{"text":s}}),
                "agent_message_chunk"
            ));
        }
        assert!(!st.route_subagent(&parent, &json!({}), "agent_message_chunk"));
        assert!(st.route_subagent(
            &parent,
            &json!({"subagentSessionId":"child","state":"completed"}),
            "subagent_state_update"
        ));
        assert_eq!(st.subagents[0]["messages"][1]["text"], "hi!");
        assert_eq!(st.subagents[0]["state"], "completed");
        assert_eq!(st.subagents[0]["root"], "parent");
        st.route_subagent(
            &child,
            &json!({"senderSessionId":"parent","content":[{"type":"text","text":"more"}]}),
            "session_message",
        );
        assert_eq!(
            st.subagents[0]["messages"][2],
            json!({"role":"user","text":"more"})
        );
        st.clear_background_tasks();
        assert!(st.subagents.is_empty());
    }
}

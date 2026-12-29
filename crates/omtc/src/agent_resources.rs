//! Manage native agent resources over the authenticated device catalog.
//! Client selects a known source by index and path; never accept arbitrary file names.
mod install;
use anyhow::{Context, Result, anyhow, bail, ensure};
use jsonc_parser::cst::{CstInputValue as Input, CstRootNode};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

#[derive(Default, Deserialize)]
#[serde(default)]
pub(crate) struct Request {
    agent: String,
    adapter: bool,
    mirror: bool,
    registry: String,
    job_id: String,
    cwd: String,
    kind: String,
    action: String,
    source: String,
    name: String,
    revision: String,
    content: String,
    config: Value,
    origin: String,
    subdir: String,
}

struct Source {
    path: PathBuf,
    project: bool,
    key: &'static str,
}
fn sources(home: &Path, r: &Request) -> Result<Vec<Source>> {
    let mut out = Vec::new();
    for project in [false, true] {
        let root = if project {
            if r.cwd.is_empty() || r.cwd == "~" {
                continue;
            }
            ensure!(
                Path::new(&r.cwd).is_absolute(),
                "Choose an absolute project directory"
            );
            let dir = fs::canonicalize(&r.cwd).context("Project directory not found")?;
            ensure!(dir.is_dir(), "Invalid project directory");
            if dir == home {
                continue;
            }
            dir
        } else {
            home.to_owned()
        };
        let repo = root
            .ancestors()
            .take_while(|p| *p != home)
            .find(|p| p.join(".git").exists());
        let mut add = |name: &str, key| {
            let mut path = root.join(name);
            if project && repo.is_some() && !path.exists() {
                for parent in root.ancestors().take_while(|p| *p != home) {
                    let candidate = parent.join(name);
                    if candidate.exists() || parent.join(".git").exists() {
                        path = candidate;
                        break;
                    }
                }
            }
            if !out.iter().any(|s: &Source| s.path == path) {
                out.push(Source { path, project, key });
            }
        };
        if r.kind == "skills" {
            let dirs: &[&str] = match (r.agent.as_str(), project) {
                ("codex", false) => &[".agents/skills", ".codex/skills"],
                ("codex" | "antigravity", true) => &[".agents/skills"],
                ("claude", _) => &[".claude/skills"],
                ("antigravity", false) => &[".gemini/config/skills", ".gemini/antigravity/skills"],
                ("pi", false) => &[".pi/agent/skills", ".agents/skills"],
                ("pi", true) => &[".pi/skills", ".agents/skills"],
                ("qoder", _) => &[".qoder/skills"],
                ("opencode", false) => &[
                    ".config/opencode/skills",
                    ".agents/skills",
                    ".claude/skills",
                ],
                ("opencode", true) => &[".opencode/skills", ".agents/skills", ".claude/skills"],
                _ => bail!("Unsupported agent"),
            };
            for dir in dirs {
                add(dir, "")
            }
        } else {
            ensure!(r.kind == "mcp", "Unsupported resource type");
            match (r.agent.as_str(), project) {
                ("codex", _) => add(".codex/config.toml", "mcp_servers"),
                ("claude", false) => add(".claude.json", "mcpServers"),
                ("claude", true) => add(".mcp.json", "mcpServers"),
                ("qoder", _) => {
                    add(".qoder/settings.json", "mcpServers");
                    if project {
                        add(".mcp.json", "mcpServers");
                        if root.join(".qoder/settings.local.json").exists() {
                            add(".qoder/settings.local.json", "mcpServers")
                        }
                    }
                }
                ("pi", false) => {
                    add(".pi/agent/mcp.json", "mcpServers");
                    if root.join(".config/mcp/mcp.json").exists() {
                        add(".config/mcp/mcp.json", "mcpServers")
                    }
                }
                ("pi", true) => {
                    add(".pi/mcp.json", "mcpServers");
                    if root.join(".mcp.json").exists() {
                        add(".mcp.json", "mcpServers")
                    }
                }
                ("antigravity", true) => add(".agents/mcp_config.json", "mcpServers"),
                ("antigravity", false) => add(".gemini/config/mcp_config.json", "mcpServers"),
                ("opencode", _) => {
                    let prefix = if project { "" } else { ".config/opencode/" };
                    let plain = format!("{prefix}opencode.json");
                    let commented = format!("{plain}c");
                    let base = repo
                        .filter(|_| {
                            project
                                && !root.join(&plain).exists()
                                && !root.join(&commented).exists()
                        })
                        .unwrap_or(&root);
                    if base.join(&plain).exists() || !base.join(&commented).exists() {
                        add(&plain, "mcp")
                    }
                    if base.join(&commented).exists() {
                        add(&commented, "mcp")
                    }
                }
                _ => bail!("Unsupported agent"),
            }
        }
    }
    Ok(out)
}
const MAX_SKILL: u64 = 56 * 1024;
fn read(path: &Path, max: u64) -> Result<String> {
    let m = fs::metadata(path)?;
    ensure!(
        m.is_file() && m.len() <= max,
        "File too large or not a regular file"
    );
    Ok(fs::read_to_string(path)?)
}
fn revision(raw: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(raw.as_bytes()))
}
fn write(path: &Path, old: Option<&str>, raw: &str) -> Result<()> {
    ensure!(!path.is_symlink(), "Cannot overwrite a symbolic link");
    let dir = path.parent().context("Missing parent directory")?;
    fs::create_dir_all(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(raw.as_bytes())?;
    tmp.as_file().sync_all()?;
    if let Some(prev) = old {
        ensure!(
            fs::read_to_string(path)? == prev,
            "File changed. Refresh and retry."
        );
        tmp.persist(path)?;
    } else {
        tmp.persist_noclobber(path)?;
    }
    Ok(())
}
fn component(s: &str) -> Result<()> {
    ensure!(
        !s.is_empty()
            && s.len() <= 200
            && !s.starts_with('.')
            && !s.contains(['/', '\\', ':'])
            && !s.chars().any(char::is_control)
            && s.trim() == s,
        "Invalid name"
    );
    Ok(())
}
fn skill_file(dir: &Path, enabled: bool) -> PathBuf {
    dir.join(if enabled {
        "SKILL.md"
    } else {
        "SKILL.md.omt-disabled"
    })
}
fn skill_meta(raw: &str, field: &str) -> String {
    let mut lines = raw.lines();
    if lines.next().map(str::trim) != Some("---") {
        return String::new();
    }
    lines
        .take_while(|l| l.trim() != "---")
        .find_map(|line| line.strip_prefix(field)?.strip_prefix(':'))
        .unwrap_or("")
        .trim()
        .trim_matches(['\'', '"'])
        .chars()
        .take(240)
        .collect()
}
fn list_skills(s: &Source) -> Result<Vec<Value>> {
    let mut items = vec![];
    if !s.path.try_exists()? {
        return Ok(items);
    }
    for entry in fs::read_dir(&s.path)? {
        let dir = entry?.path();
        let Some(name) = dir.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if component(name).is_err() {
            continue;
        }
        let enabled = skill_file(&dir, true).is_file();
        let file = skill_file(&dir, enabled);
        if !file.is_file() {
            continue;
        }
        let readonly = dir.is_symlink() || file.is_symlink();
        let raw = read(&file, MAX_SKILL);
        let issue = raw.as_ref().err().map(|e| e.to_string());
        let text = raw.unwrap_or_default();
        items.push(json!({"name":name,"title":skill_meta(&text,"name"),"description":skill_meta(&text,"description"),"enabled":enabled,"readonly":readonly||issue.is_some(),"issue":issue,"revision":revision(&text)}));
    }
    items.sort_by_key(|v| v["name"].as_str().unwrap_or_default().to_lowercase());
    Ok(items)
}
fn copy_skill(from: &Path, to: &Path, left: &mut (u64, usize), depth: u8) -> Result<()> {
    ensure!(depth < 20 && from.is_dir(), "Invalid skill directory");
    fs::create_dir(to)?;
    for item in fs::read_dir(from)? {
        let item = item?;
        if item.file_name() == ".git" {
            continue;
        }
        let t = item.file_type()?;
        ensure!(
            left.1 > 0 && (t.is_file() || t.is_dir()),
            "Too many files or unsupported link in skill"
        );
        left.1 -= 1;
        let dest = to.join(item.file_name());
        if t.is_dir() {
            copy_skill(&item.path(), &dest, left, depth + 1)?
        } else {
            let len = item.metadata()?.len();
            ensure!(left.0 >= len, "Skill exceeds 16 MiB");
            left.0 -= len;
            fs::copy(item.path(), dest)?;
        }
    }
    Ok(())
}
fn skill_action(s: &Source, r: &Request) -> Result<Value> {
    let dir = s.path.join(&r.name);
    if r.action == "install" || r.action == "create" {
        fs::create_dir_all(&s.path)?;
        ensure!(
            !dir.try_exists()? && !dir.is_symlink(),
            "Skill already exists"
        );
        let tmp = tempfile::tempdir_in(&s.path)?;
        let stage = tmp.path().join("content");
        if r.action == "install" {
            let from = Path::new(&r.origin);
            ensure!(
                from.is_absolute() && !from.is_symlink(),
                "Select a local skill directory or HTTPS repository"
            );
            let from = from.canonicalize()?;
            ensure!(
                !tmp.path().canonicalize()?.starts_with(&from),
                "Cannot install a directory into itself"
            );
            let manifest = from.join("SKILL.md");
            ensure!(!manifest.is_symlink(), "Expected a regular SKILL.md file");
            check_skill(&read(&manifest, MAX_SKILL)?)?;
            copy_skill(&from, &stage, &mut (16 * 1024 * 1024, 512), 0)?;
        } else {
            check_skill(&r.content)?;
            write(&skill_file(&stage, true), None, &r.content)?;
        }
        fs::rename(stage, dir)?;
        return Ok(json!({}));
    }
    let enabled = skill_file(&dir, true).is_file();
    let file = skill_file(&dir, enabled);
    let raw = read(&file, MAX_SKILL)?;
    if r.action == "read" {
        return Ok(json!({"content":raw,"revision":revision(&raw)}));
    }
    ensure!(
        !file.is_symlink() && !dir.is_symlink(),
        "Manage linked skills at their source"
    );
    ensure!(
        r.revision == revision(&raw),
        "Skill changed. Refresh and retry."
    );
    match r.action.as_str() {
        "save" => {
            check_skill(&r.content)?;
            write(&file, Some(&raw), &r.content)?
        }
        "enable" | "disable" => {
            ensure!(enabled == (r.action == "disable"), "Skill state changed");
            let dest = skill_file(&dir, !enabled);
            ensure!(
                !dest.try_exists()? && !dest.is_symlink(),
                "Conflicting skill file"
            );
            fs::rename(file, dest)?;
        }
        "delete" => {
            let trash = s
                .path
                .parent()
                .context("Invalid skill path")?
                .join(".omt-removed-skills");
            fs::create_dir_all(&trash)?;
            let backup = tempfile::tempdir_in(trash)?;
            fs::rename(dir, backup.path().join(&r.name))?;
            return Ok(json!({"backup":backup.keep()}));
        }
        _ => bail!("Unsupported skill action"),
    }
    Ok(json!({}))
}
fn check_skill(raw: &str) -> Result<()> {
    ensure!(
        raw.len() as u64 <= MAX_SKILL
            && !skill_meta(raw, "name").is_empty()
            && !skill_meta(raw, "description").is_empty(),
        "SKILL.md needs name and description in front matter"
    );
    Ok(())
}

fn input(v: &Value) -> Input {
    match v {
        Value::Null => Input::Null,
        Value::Bool(b) => Input::Bool(*b),
        Value::Number(n) => Input::Number(n.to_string()),
        Value::String(s) => Input::String(s.clone()),
        Value::Array(a) => Input::Array(a.iter().map(input).collect()),
        Value::Object(m) => Input::Object(m.iter().map(|(k, v)| (k.clone(), input(v))).collect()),
    }
}
fn config(s: &Source) -> Result<(Option<String>, Value)> {
    if !s.path.try_exists()? {
        return Ok((None, json!({})));
    }
    let text = read(&s.path, 4 * 1024 * 1024)?;
    let obj: Value = if s.key == "mcp_servers" {
        toml_edit::de::from_str(&text).map_err(|_| anyhow!("Invalid TOML configuration"))?
    } else {
        CstRootNode::parse(&text, &Default::default())
            .map_err(|_| anyhow!("Invalid JSON configuration"))?
            .to_serde_value()
            .context("Empty configuration")?
    };
    ensure!(obj.is_object(), "Expected a configuration object");
    let entries = obj.get(s.key).cloned().unwrap_or(json!({}));
    ensure!(entries.is_object(), "Expected a server map");
    Ok((Some(text), entries))
}
fn patch(s: &Source, old: Option<&str>, name: &str, new: Option<&Value>) -> Result<()> {
    let text = if s.key == "mcp_servers" {
        let mut doc = old
            .unwrap_or("")
            .parse::<toml_edit::DocumentMut>()
            .map_err(|_| anyhow!("Invalid TOML"))?;
        let servers = doc
            .entry(s.key)
            .or_insert(toml_edit::Item::Table(toml_edit::Table::new()))
            .as_table_like_mut()
            .context("Expected TOML table")?;
        if let Some(v) = new {
            let table = toml_edit::ser::to_document(v)
                .map_err(|_| anyhow!("Invalid MCP TOML values"))?
                .into_table();
            servers.insert(name, toml_edit::Item::Table(table));
        } else {
            servers.remove(name);
        }
        doc.to_string()
    } else {
        let doc = CstRootNode::parse(old.unwrap_or("{}"), &Default::default())
            .map_err(|_| anyhow!("Invalid JSON"))?;
        let servers = doc
            .object_value()
            .and_then(|o| o.object_value_or_create(s.key))
            .context("Expected a server map")?;
        match (servers.get(name), new) {
            (Some(p), Some(v)) => p.set_value(input(v)),
            (None, Some(v)) => {
                servers.append(name, input(v));
            }
            (Some(p), None) => p.remove(),
            _ => bail!("MCP server is missing"),
        }
        doc.to_string()
    };
    ensure!(text.len() <= 4 * 1024 * 1024, "Configuration too large");
    write(&s.path, old, &text)
}
const HIDDEN: &str = "••••";
fn mask(v: &Value) -> Value {
    match v {
        Value::Object(map) => {
            Value::Object(map.iter().map(|(k, v)| (k.clone(), mask(v))).collect())
        }
        Value::Array(list) => Value::Array(list.iter().map(mask).collect()),
        Value::String(_) => json!(HIDDEN),
        _ => v.clone(),
    }
}
fn redacted(cfg: &Value) -> Value {
    let mut result = mask(cfg);
    for field in ["command", "type", "url", "serverUrl", "httpUrl", "cwd"] {
        if let Some(v) = cfg.get(field) {
            if field == "command" && v.is_array() {
                if let Some(first) = v.get(0) {
                    result[field][0] = first.clone()
                }
            } else if let Some(t) = v.as_str() {
                if field.ends_with("Url") || field == "url" {
                    if let Ok(u) = reqwest::Url::parse(t)
                        && u.username().is_empty()
                        && u.password().is_none()
                        && u.query().is_none()
                        && u.fragment().is_none()
                        && matches!(u.path(), "/" | "/mcp" | "/sse")
                    {
                        result[field] = v.clone()
                    }
                } else if !t.contains(char::is_whitespace) {
                    result[field] = v.clone()
                }
            }
        }
    }
    result
}
fn unmask(v: &mut Value, old: &Value) -> Result<()> {
    match v {
        Value::Object(m) => {
            for (k, item) in m {
                unmask(item, &old[k])?
            }
        }
        Value::Array(a) => {
            for (i, item) in a.iter_mut().enumerate() {
                unmask(item, &old[i])?
            }
        }
        Value::String(t) if t == HIDDEN => {
            ensure!(old.is_string(), "Cannot move a hidden value");
            *v = old.clone()
        }
        _ => {}
    }
    Ok(())
}
fn url(v: &Value) -> Option<&str> {
    ["url", "serverUrl", "httpUrl"]
        .iter()
        .find_map(|k| v[*k].as_str())
}
fn validate(agent: &str, v: &Value) -> Result<()> {
    ensure!(v.is_object(), "Expected an MCP server object");
    let remote = url(v);
    ensure!(
        remote.is_some() != v.get("command").is_some(),
        "Specify either a command or URL"
    );
    if let Some(t) = remote {
        ensure!(
            t.starts_with("https://") || t.starts_with("http://"),
            "Expected HTTP(S) URL"
        );
        if agent == "opencode" {
            ensure!(v["type"] == "remote", "OpenCode expects type remote")
        }
    } else if agent == "opencode" {
        ensure!(
            v["type"] == "local" && v["command"][0].is_string(),
            "OpenCode expects type local and a command array"
        )
    } else {
        ensure!(
            v["command"].as_str().is_some_and(|t| !t.trim().is_empty()),
            "Expected a command string"
        )
    }
    Ok(())
}
fn server_item(name: &str, c: &Value, paused: bool) -> Value {
    json!({"name":name,"enabled":!paused&&c["enabled"]!=false&&c["disabled"]!=true,"paused":paused,
 "transport":if url(c).is_some(){"HTTP"}else{"stdio"},"revision":revision(&c.to_string())})
}
// Agents without a native enable bit must not receive unknown fields.
// Save a private copy before removing the entry. A live entry always wins.
fn paused_source(home: &Path, s: &Source) -> Source {
    let file = format!("{}.json", revision(&s.path.to_string_lossy()));
    Source {
        path: home.join(".omt/paused-mcp").join(file),
        project: false,
        key: "servers",
    }
}
fn list_servers(home: &Path, s: &Source) -> Result<Vec<Value>> {
    let (_, live) = config(s)?;
    let (_, paused) = config(&paused_source(home, s))?;
    let mut out = vec![];
    for (key, c) in live.as_object().unwrap() {
        out.push(server_item(key, c, false))
    }
    for (key, c) in paused.as_object().unwrap() {
        if live.get(key).is_none() {
            out.push(server_item(key, c, true))
        }
    }
    Ok(out)
}
fn server_action(home: &Path, s: &Source, r: &Request) -> Result<Value> {
    let (old, live) = config(s)?;
    let backup = paused_source(home, s);
    let (saved, paused) = config(&backup)?;
    let off = live.get(&r.name).is_none() && paused.get(&r.name).is_some();
    let cfg = if off {
        &paused[&r.name]
    } else {
        &live[&r.name]
    };
    if r.action == "create" {
        ensure!(live.get(&r.name).is_none() && !off, "MCP already exists");
        validate(&r.agent, &r.config)?;
        patch(s, old.as_deref(), &r.name, Some(&r.config))?;
        return Ok(json!({}));
    }
    ensure!(
        cfg.is_object() && revision(&cfg.to_string()) == r.revision,
        "Configuration changed. Refresh and retry."
    );
    let mut changed = cfg.clone();
    match r.action.as_str() {
        "read" => return Ok(json!({"config":redacted(cfg)})),
        "test" => {
            ensure!(
                !off && cfg["enabled"] != false && cfg["disabled"] != true,
                "Enable this MCP first"
            );
            return Ok(json!({"probe":cfg}));
        }
        "save" => {
            changed = r.config.clone();
            unmask(&mut changed, cfg)?;
            validate(&r.agent, &changed)?;
        }
        "delete" => {
            if paused.get(&r.name).is_some() {
                patch(&backup, saved.as_deref(), &r.name, None)?
            }
            if !off {
                patch(s, old.as_deref(), &r.name, None)?
            }
            return Ok(json!({}));
        }
        "enable" | "disable" => {
            let on = r.action == "enable";
            if off {
                ensure!(on, "Already disabled");
                patch(s, old.as_deref(), &r.name, Some(cfg))?;
                patch(&backup, saved.as_deref(), &r.name, None)?;
                return Ok(json!({}));
            }
            if s.key == "mcp" || s.key == "mcp_servers" || cfg["enabled"].is_boolean() {
                changed["enabled"] = json!(on)
            } else if cfg["disabled"].is_boolean() {
                changed["disabled"] = json!(!on)
            } else {
                ensure!(!on, "Already enabled");
                patch(&backup, saved.as_deref(), &r.name, Some(cfg))?;
                patch(s, old.as_deref(), &r.name, None)?;
                return Ok(json!({}));
            }
        }
        _ => bail!("Unsupported MCP action"),
    }
    if off {
        patch(&backup, saved.as_deref(), &r.name, Some(&changed))?
    } else {
        patch(s, old.as_deref(), &r.name, Some(&changed))?
    }
    Ok(json!({}))
}

fn execute(home: &Path, r: &Request) -> Result<Value> {
    let roots = sources(home, r)?;
    if r.action == "list" {
        let mut groups = vec![];
        for s in roots {
            let result = if r.kind == "skills" {
                list_skills(&s)
            } else {
                list_servers(home, &s)
            };
            let (items, issue) = match result {
                Ok(items) => (items, None),
                Err(e) => (vec![], Some(e.to_string())),
            };
            groups.push(json!({"source":s.path,"project":s.project,"items":items,"issue":issue}));
        }
        return Ok(json!({"groups":groups}));
    }
    component(&r.name)?;
    let s = roots
        .iter()
        .find(|s| s.path == Path::new(&r.source))
        .context("Unknown resource location")?;
    if r.kind == "skills" {
        skill_action(s, r)
    } else {
        server_action(home, s, r)
    }
}

async fn run(mut r: Request) -> Result<Value> {
    if r.kind == "runtime" {
        return install::handle(r);
    }
    let home = std::env::home_dir()
        .context("Missing home")?
        .canonicalize()?;
    let mut staging = None;
    if r.kind == "skills" && r.action == "install" && r.origin.starts_with("https://") {
        let url = reqwest::Url::parse(&r.origin).map_err(|_| anyhow!("Invalid repository URL"))?;
        ensure!(
            url.username().is_empty() && url.password().is_none() && url.query().is_none(),
            "Use a public HTTPS repository URL"
        );
        let temp = tempfile::tempdir()?;
        let target = temp.path().join("repo");
        let status = tokio::time::timeout(
            Duration::from_secs(30),
            Command::new("git")
                .kill_on_drop(true)
                .env("GIT_TERMINAL_PROMPT", "0")
                .args([
                    "-c",
                    "credential.helper=",
                    "clone",
                    "--quiet",
                    "--depth=1",
                    "--",
                    url.as_str(),
                ])
                .arg(&target)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status(),
        )
        .await
        .context("Git download timed out")??;
        ensure!(
            status.success(),
            "Git clone failed. Check the public repository URL."
        );
        let path = target.join(&r.subdir).canonicalize()?;
        ensure!(
            path.starts_with(target.canonicalize()?),
            "Invalid skill subdirectory"
        );
        r.origin = path.to_string_lossy().into_owned();
        staging = Some(temp)
    }
    let cwd = if r.cwd.is_empty() || r.cwd == "~" {
        home.clone()
    } else {
        PathBuf::from(&r.cwd)
    };
    let test = r.action == "test" && r.kind == "mcp";
    let result = tokio::task::spawn_blocking(move || {
        let _temp = staging;
        let dir = home.join(".omt");
        fs::create_dir_all(&dir)?;
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join("agent-resources.lock"))?;
        fs2::FileExt::try_lock_exclusive(&lock)
            .context("Agent configuration busy, retry shortly")?;
        execute(&home, &r)
    })
    .await??;
    if test {
        let started = std::time::Instant::now();
        let count = tokio::time::timeout(Duration::from_secs(10), probe(&result["probe"], &cwd))
            .await
            .context("MCP timed out (10s)")??;
        return Ok(json!({"tools":count,"ms":started.elapsed().as_millis()}));
    }
    Ok(result)
}
pub(crate) async fn handle(r: Request) -> Value {
    match run(r).await {
        Ok(v) if v.to_string().len() <= 512 * 1024 => v,
        Ok(_) => json!({"error":"Resource list too large"}),
        Err(e) => json!({"error":e.to_string()}),
    }
}

fn rpc(id: u32) -> Value {
    match id {
        1 => {
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"omtc","version":"1"}}})
        }
        2 => json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        _ => json!({"jsonrpc":"2.0","id":3,"method":"tools/list","params":{}}),
    }
}
fn response(v: &Value, id: u32) -> Result<usize> {
    ensure!(
        v["id"] == id && v.get("result").is_some(),
        "MCP request rejected"
    );
    if id == 1 {
        return Ok(0);
    }
    ensure!(
        v["result"].get("nextCursor").is_none_or(Value::is_null),
        "MCP returned multiple pages of tools"
    );
    Ok(v["result"]["tools"]
        .as_array()
        .context("Invalid tool list")?
        .len())
}
async fn probe(c: &Value, cwd: &Path) -> Result<usize> {
    if let Some(addr) = url(c) {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        let mut sid = None;
        for id in 1..=3 {
            let mut req = client
                .post(addr)
                .header("Accept", "application/json, text/event-stream")
                .json(&rpc(id));
            for field in ["headers", "http_headers"] {
                if let Some(headers) = c[field].as_object() {
                    for (k, v) in headers {
                        req = req.header(k, v.as_str().context("Invalid HTTP header")?)
                    }
                }
            }
            if let Some(ref value) = sid {
                req = req.header("Mcp-Session-Id", value)
            }
            if id > 1 {
                req = req.header("MCP-Protocol-Version", "2025-03-26");
            }
            let mut res = req
                .send()
                .await
                .map_err(|_| anyhow!("MCP connection failed. Check URL, TLS and network."))?;
            ensure!(res.status().is_success(), "MCP HTTP {}", res.status());
            if id == 2 {
                continue;
            }
            if id == 1 {
                sid = res.headers().get("Mcp-Session-Id").cloned()
            }
            let mut bytes = vec![];
            let mut reply = None;
            while let Some(data) = res
                .chunk()
                .await
                .map_err(|_| anyhow!("MCP stream interrupted"))?
            {
                ensure!(
                    bytes.len() + data.len() <= 1024 * 1024,
                    "MCP reply too large"
                );
                bytes.extend_from_slice(&data);
                if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
                    reply = Some(v);
                    break;
                }
                if let Some(v) = bytes
                    .split(|b| *b == b'\n')
                    .filter_map(|line| {
                        serde_json::from_slice::<Value>(line.strip_prefix(b"data:")?).ok()
                    })
                    .find(|v| v["id"] == id)
                {
                    reply = Some(v);
                    break;
                }
            }
            let count = response(&reply.context("No MCP response")?, id)?;
            if id == 3 {
                return Ok(count);
            }
        }
        bail!("Incomplete MCP handshake")
    }
    use std::process::Stdio;
    use tokio::io::AsyncReadExt;
    let (cmd, args) = if let Some(arr) = c["command"].as_array() {
        (
            arr.first().and_then(Value::as_str),
            arr.get(1..).unwrap_or_default(),
        )
    } else {
        (
            c["command"].as_str(),
            c["args"].as_array().map(Vec::as_slice).unwrap_or_default(),
        )
    };
    let mut proc = Command::new(cmd.context("Missing MCP command")?);
    proc.current_dir(c["cwd"].as_str().map(Path::new).unwrap_or(cwd))
        .env("PATH", crate::acp_registry::effective_agent_path());
    for arg in args {
        proc.arg(arg.as_str().context("Invalid arguments")?);
    }
    for field in ["env", "environment"] {
        if let Some(env) = c[field].as_object() {
            for (k, v) in env {
                proc.env(k, v.as_str().context("Invalid environment")?);
            }
        }
    }
    let mut child = proc
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("MCP command failed to start")?;
    let mut stdin = child.stdin.take().context("Missing stdin")?;
    let mut lines = BufReader::new(
        child
            .stdout
            .take()
            .context("Missing stdout")?
            .take(1024 * 1024),
    )
    .lines();
    for id in 1..=3 {
        stdin.write_all(format!("{}\n", rpc(id)).as_bytes()).await?;
        if id == 2 {
            continue;
        }
        loop {
            let line = lines
                .next_line()
                .await?
                .context("MCP closed before replying")?;
            if let Ok(v) = serde_json::from_str::<Value>(&line)
                && v["id"] == id
            {
                let count = response(&v, id)?;
                if id == 3 {
                    return Ok(count);
                }
                break;
            }
        }
    }
    bail!("Incomplete MCP handshake")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_copies_skill_files_without_repository_and_refuses_overwrite() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let from = home.join("local");
        fs::create_dir_all(from.join(".git")).unwrap();
        fs::write(
            from.join("SKILL.md"),
            "---\nname: example\ndescription: demo\n---\n",
        )
        .unwrap();
        fs::write(from.join("asset.txt"), "example").unwrap();
        let mut r = Request {
            agent: "pi".into(),
            kind: "skills".into(),
            name: "example".into(),
            action: "install".into(),
            origin: from.to_string_lossy().into(),
            ..Default::default()
        };
        let dest = &sources(&home, &r).unwrap()[0].path;
        r.source = dest.to_string_lossy().into();
        execute(&home, &r).unwrap();
        assert!(dest.join("example/asset.txt").exists());
        assert!(!dest.join("example/.git").exists());
        assert!(execute(&home, &r).is_err());
    }
    #[tokio::test]
    async fn http_mcp_carries_session_and_lists_tools() {
        use tokio::io::AsyncReadExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for id in 1..=3 {
                let (stream, _) = listener.accept().await.unwrap();
                let mut io = BufReader::new(stream);
                let mut headers = String::new();
                while !headers.ends_with("\r\n\r\n") {
                    assert!(io.read_line(&mut headers).await.unwrap() > 0);
                }
                let headers = headers.to_lowercase();
                if id > 1 {
                    assert!(headers.contains("mcp-session-id: test-session"));
                }
                let len: usize = headers
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length: "))
                    .unwrap()
                    .parse()
                    .unwrap();
                let mut bytes = vec![0; len];
                io.read_exact(&mut bytes).await.unwrap();
                assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), rpc(id));
                let body = match id {
                    1 => r#"{"id":1,"result":{"protocolVersion":"2025-03-26"}}"#,
                    2 => "",
                    _ => "data: {\"id\":3,\"result\":{\"tools\":[{},{}]}}\n\n",
                };
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nMcp-Session-Id: test-session\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                );
                io.get_mut().write_all(reply.as_bytes()).await.unwrap();
            }
        });
        let cfg = json!({"url":format!("http://{addr}/mcp")});
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(4), probe(&cfg, Path::new(".")))
                .await
                .unwrap()
                .unwrap(),
            2
        );
        server.await.unwrap();
    }
    #[test]
    fn nested_session_uses_project_jsonc_and_keeps_explicit_local_config() {
        let tmp = tempfile::tempdir().unwrap();
        let h = tmp.path().canonicalize().unwrap();
        let repo = h.join("repo");
        let nested = repo.join("src");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(&nested).unwrap();
        let root_file = repo.join("opencode.jsonc");
        fs::write(&root_file, "{}").unwrap();
        let r = Request {
            agent: "opencode".into(),
            cwd: nested.to_string_lossy().into(),
            kind: "mcp".into(),
            ..Default::default()
        };
        assert_eq!(sources(&h, &r).unwrap().last().unwrap().path, root_file);
        let local = nested.join("opencode.json");
        fs::write(&local, "{}").unwrap();
        assert_eq!(sources(&h, &r).unwrap().last().unwrap().path, local);
    }

    #[test]
    fn interrupted_pause_prefers_live_config() {
        let tmp = tempfile::tempdir().unwrap();
        let h = tmp.path();
        let r = Request {
            agent: "claude".into(),
            kind: "mcp".into(),
            ..Default::default()
        };
        let root = &sources(h, &r).unwrap()[0];
        let saved = paused_source(h, root);
        patch(&saved, None, "demo", Some(&json!({"command":"older"}))).unwrap();
        patch(root, None, "demo", Some(&json!({"command":"newer"}))).unwrap();
        let items = list_servers(h, root).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["enabled"], true);
        assert_eq!(
            items[0]["revision"],
            revision(&json!({"command":"newer"}).to_string())
        );
    }

    #[test]
    fn all_native_sources_isolate_project_and_restore_mcp() {
        let tmp = tempfile::tempdir().unwrap();
        let h = &tmp.path().canonicalize().unwrap();
        let d = h.join("project");
        fs::create_dir(&d).unwrap();
        for agent in ["claude", "codex", "opencode", "pi", "qoder", "antigravity"] {
            let mut r = Request {
                agent: agent.into(),
                kind: "mcp".into(),
                cwd: d.to_string_lossy().into(),
                name: "test-server".into(),
                action: "create".into(),
                config: if agent == "opencode" {
                    json!({"type":"local","command":["sample","secret"]})
                } else {
                    json!({"command":"sample","env":{"TOKEN":"secret"}})
                },
                ..Default::default()
            };
            let roots = sources(h, &r).unwrap();
            let p = roots.iter().find(|s| s.project).unwrap();
            r.source = p.path.to_string_lossy().into();
            execute(h, &r).unwrap();
            assert!(!roots[0].path.exists());
            for action in ["read", "disable", "enable", "delete"] {
                let items = list_servers(h, p).unwrap();
                assert_eq!(items.len(), 1);
                assert!(!json!(items).to_string().contains("secret"));
                assert_eq!(items[0]["enabled"], action != "enable");
                r.revision = items[0]["revision"].as_str().unwrap().into();
                r.action = action.into();
                let out = execute(h, &r).unwrap();
                assert!(!out.to_string().contains("secret"));
                if action == "read" {
                    r.action = "save".into();
                    r.config = out["config"].clone();
                    execute(h, &r).unwrap();
                    assert!(read(&p.path, 10000).unwrap().contains("secret"));
                }
            }
            assert!(list_servers(h, p).unwrap().is_empty());
        }
    }
    #[test]
    fn opencode_jsonc_keeps_comments_and_rejects_stale_edits() {
        let tmp = tempfile::tempdir().unwrap();
        let h = tmp.path();
        let path = h.join(".config/opencode/opencode.jsonc");
        write(&path,None,"{\n// keep\n\"model\":\"original\", \"mcp\":{\"a\":{\"type\":\"remote\",\"url\":\"https://example.org/mcp\",\"headers\":{\"Authorization\":\"private\"}},},}").unwrap();
        let mut r = Request {
            agent: "opencode".into(),
            kind: "mcp".into(),
            source: path.to_string_lossy().into(),
            name: "a".into(),
            action: "disable".into(),
            ..Default::default()
        };
        let root = &sources(h, &r).unwrap()[0];
        r.revision = list_servers(h, root).unwrap()[0]["revision"]
            .as_str()
            .unwrap()
            .into();
        execute(h, &r).unwrap();
        assert!(execute(h, &r).is_err());
        let text = read(&path, 9999).unwrap();
        for f in ["// keep", "private", "original"] {
            assert!(text.contains(f))
        }
        assert_eq!(config(root).unwrap().1["a"]["enabled"], false);
    }
    #[test]
    fn skill_lifecycle_and_stale_writes() {
        let tmp = tempfile::tempdir().unwrap();
        let h = tmp.path();
        let mut r = Request {
            agent: "codex".into(),
            kind: "skills".into(),
            action: "create".into(),
            name: "demo".into(),
            content: "---\nname: demo\ndescription: check\n---\nHello".into(),
            ..Default::default()
        };
        let root = &sources(h, &r).unwrap()[0];
        r.source = root.path.to_string_lossy().into();
        execute(h, &r).unwrap();
        r.action = "save".into();
        assert!(execute(h, &r).is_err());
        r.revision = revision(&r.content);
        for action in ["disable", "enable", "delete"] {
            r.action = action.into();
            execute(h, &r).unwrap();
        }
        assert!(list_skills(root).unwrap().is_empty());
        r.name = "../escape".into();
        r.action = "create".into();
        assert!(execute(h, &r).is_err());
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn stdio_handshake_lists_tools_without_calling_them() {
        let c = json!({"command":"/bin/sh","args":["-c",r#"read init; echo '{"id":1,"result":{}}'; read note; read tools; echo '{"id":3,"result":{"tools":[{"name":"find"}]}}'"#]});
        assert_eq!(probe(&c, Path::new("/")).await.unwrap(), 1);
    }
}

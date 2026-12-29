//! Repair only an incomplete, single-package npx install. No paths, package
//! specs, commands or stderr from the viewer are used for filesystem operations.
use super::{AcpAgentDescriptor, agent_command_with_options, home_dir, resolve_agent};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Repaired,
    Unconfirmed,
    Unsupported,
    Busy,
    Failed,
}

// libnpmexec uses the first 16 hex digits of SHA-512(package spec).
// Require both the built-in descriptor and the actual npx manifest to agree.
pub(super) fn target(agent: &AcpAgentDescriptor) -> Option<(&'static str, &'static str)> {
    if agent.source != "adapter" || !agent.available || !super::is_npx_command(&agent.command) {
        return None;
    }
    let (pkg, key) = match agent.id.as_str() {
        "claude" => ("@agentclientprotocol/claude-agent-acp", "d820eb7d96bc2600"),
        "codex" => ("@agentclientprotocol/codex-acp", "4877722a062902ce"),
        "pi" => ("@openma/pi-acp", "1838d32e444bd871"),
        _ => return None,
    };
    (agent.args == ["-y", pkg]).then_some((pkg, key))
}

fn preferred_bin_name(agent_id: &str) -> Option<&'static str> {
    match agent_id {
        "claude" => Some("claude-agent-acp"),
        "codex" => Some("codex-acp"),
        "pi" => Some("openma-pi-acp"),
        _ => None,
    }
}

fn default_cache_root() -> Option<PathBuf> {
    let base = std::env::var_os("npm_config_cache")
        .or_else(|| std::env::var_os("NPM_CONFIG_CACHE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            #[cfg(windows)]
            {
                std::env::var_os("LOCALAPPDATA")
                    .or_else(|| std::env::var_os("APPDATA"))
                    .filter(|v| !v.is_empty())
                    .map(|dir| PathBuf::from(dir).join("npm-cache"))
            }
            #[cfg(not(windows))]
            {
                home_dir().map(|h| h.join(".npm"))
            }
        })?;
    let path = base.join("_npx");
    (path.is_absolute() && path.symlink_metadata().ok()?.is_dir()).then_some(path)
}

fn resolve_node_for_npx(npx_command: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    let node_name = "node.exe";
    #[cfg(not(windows))]
    let node_name = "node";

    if let Some(parent) = Path::new(npx_command).parent()
        && !parent.as_os_str().is_empty()
    {
        let sibling = parent.join(node_name);
        if sibling.is_file() {
            return Some(sibling);
        }
    }
    crate::acp_registry::find_executable("node")
}

fn resolve_pkg_bin_entry(pkg_dir: &Path, agent_id: &str) -> Option<PathBuf> {
    let manifest = read_json(&pkg_dir.join("package.json"))?;
    let bin = manifest.get("bin")?;
    let rel = match bin {
        Value::String(s) => s.as_str(),
        Value::Object(map) => preferred_bin_name(agent_id)
            .and_then(|name| map.get(name).and_then(Value::as_str))
            .or_else(|| {
                (map.len() == 1)
                    .then(|| map.values().next().and_then(Value::as_str))
                    .flatten()
            })?,
        _ => return None,
    };
    let rel = rel.trim();
    if rel.is_empty() || rel.contains(['\\', ':']) {
        return None;
    }
    let mut clean = PathBuf::new();
    for comp in Path::new(rel).components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::Normal(part) => {
                let s = part.to_str()?;
                if s.is_empty() || s.starts_with('.') {
                    return None;
                }
                clean.push(part);
            }
            _ => return None,
        }
    }
    if clean.as_os_str().is_empty() {
        return None;
    }
    let entry = pkg_dir.join(clean);
    entry.symlink_metadata().ok()?.is_file().then_some(entry)
}

fn cached_direct_launch_in(
    agent: &AcpAgentDescriptor,
    npx_root: &Path,
    node_bin: PathBuf,
) -> Option<(PathBuf, Vec<String>)> {
    let (pkg, key) = target(agent)?;
    let dir = npx_root.join(key);
    if incomplete(&dir, pkg) != Some(false) {
        return None;
    }
    let pkg_dir = dir.join("node_modules").join(pkg);
    let entry = resolve_pkg_bin_entry(&pkg_dir, &agent.id)?;
    let entry_str = entry.to_str()?.to_owned();
    Some((node_bin, vec![entry_str]))
}

/// Launch a verified, complete built-in `_npx` adapter directly via `node <entry>`
/// instead of re-entering `npx -y`, which revalidates against the npm registry on
/// every cold start and can stall 120s+ downloading large platform upgrades.
pub(super) fn cached_direct_launch(agent: &AcpAgentDescriptor) -> Option<(PathBuf, Vec<String>)> {
    let _ = target(agent)?;
    let root = default_cache_root()?;
    let node_bin = resolve_node_for_npx(&agent.command)?;
    cached_direct_launch_in(agent, &root, node_bin)
}

fn read_json(path: &Path) -> Option<Value> {
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() > 8 * 1024 * 1024 {
        return None;
    }
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

// Absent optional platform binaries are normal. npm can record interrupted
// extractions as empty entries, leaving a directory without package.json.
fn incomplete(dir: &Path, pkg: &str) -> Option<bool> {
    if dir.join("concurrency.lock").try_exists().ok()?
        || !dir.symlink_metadata().ok()?.is_dir()
        || !dir.join("node_modules").symlink_metadata().ok()?.is_dir()
        || read_json(&dir.join("package.json"))?["_npx"]["packages"] != json!([pkg])
    {
        return None;
    }
    let lock = read_json(&dir.join("package-lock.json"))?;
    let entries = lock["packages"].as_object()?;
    entries.get(&format!("node_modules/{pkg}"))?;
    for (key, entry) in entries {
        if !key.starts_with("node_modules/") || entry["optional"] == true || entry["link"] == true {
            continue;
        }
        if key
            .split('/')
            .any(|part| part.is_empty() || part.starts_with('.') || part.contains(['\\', ':']))
        {
            return None;
        }
        let manifest = dir.join(key).join("package.json");
        if !manifest.try_exists().ok()? {
            return Some(true);
        }
    }
    Some(false)
}

async fn cache_root() -> Option<PathBuf> {
    let npm = crate::acp_registry::find_executable("npm")?;
    let output = tokio::process::Command::new(npm)
        .args(["config", "get", "cache"])
        .current_dir(home_dir()?)
        .env("PATH", crate::acp_registry::effective_agent_path())
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .ok()?;
    let path = PathBuf::from(std::str::from_utf8(&output.stdout).ok()?.trim()).join("_npx");
    (output.status.success() && path.is_absolute() && path.symlink_metadata().ok()?.is_dir())
        .then_some(path)
}

pub(super) async fn diagnosis(agent: &AcpAgentDescriptor) -> &'static str {
    let Some((pkg, key)) = target(agent) else {
        return "other";
    };
    let check = async {
        let root = match default_cache_root() {
            Some(root) => root,
            None => cache_root().await?,
        };
        let dir = root.join(key);
        tokio::task::spawn_blocking(move || incomplete(&dir, pkg))
            .await
            .ok()?
    };
    match tokio::time::timeout(Duration::from_secs(3), check).await {
        Ok(Some(true)) => "npx_incomplete",
        Ok(Some(false)) => "other",
        _ => "npx",
    }
}

pub(super) async fn diagnosis_timeout(agent: &AcpAgentDescriptor) -> &'static str {
    let Some((pkg, key)) = target(agent) else {
        return "other";
    };
    let check = async {
        let root = match default_cache_root() {
            Some(root) => root,
            None => cache_root().await?,
        };
        let dir = root.join(key);
        tokio::task::spawn_blocking(move || incomplete(&dir, pkg))
            .await
            .ok()?
    };
    match tokio::time::timeout(Duration::from_secs(3), check).await {
        Ok(Some(true)) => "npx_incomplete",
        _ => "npx_timeout",
    }
}

async fn initialize(agent: &AcpAgentDescriptor, cache: &Path) -> Option<()> {
    let mut child = agent_command_with_options(agent, &HashMap::new(), cache, false, false)
        .ok()?
        .env("npm_config_cache", cache)
        .env("npm_config_ignore_scripts", "true")
        .env("npm_config_audit", "false")
        .env("npm_config_fetch_retries", "2")
        .env("npm_config_fetch_timeout", "20000")
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    #[cfg(unix)]
    let _group = super::EphemeralProcessGroupGuard { pid: child.id()? };
    let mut stdin = child.stdin.take()?;
    let request = json!({"jsonrpc":"2.0","id":1,"method":"initialize",
        "params":{"protocolVersion":1,"clientCapabilities":{}}});
    stdin
        .write_all(format!("{request}\n").as_bytes())
        .await
        .ok()?;
    let mut lines = BufReader::new(child.stdout.take()?.take(1024 * 1024)).lines();
    while let Some(line) = lines.next_line().await.ok()? {
        let Ok(reply) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if reply["id"] == 1 {
            return (reply["result"]["protocolVersion"] == 1 && reply.get("error").is_none())
                .then_some(());
        }
    }
    None
}

fn publish(live: &Path, staged: &Path, pkg: &str) -> Outcome {
    if incomplete(staged, pkg) != Some(false) {
        return Outcome::Failed;
    }
    // Another npx invocation may have fixed the original during the download.
    if incomplete(live, pkg) != Some(true) {
        return Outcome::Unconfirmed;
    }
    let Ok(backup_dir) = tempfile::Builder::new()
        .prefix(".omt-backup-")
        .tempdir_in(live.parent().unwrap())
    else {
        return Outcome::Failed;
    };
    let backup = backup_dir.keep().join(live.file_name().unwrap());
    if fs::rename(live, &backup).is_err() {
        return Outcome::Failed;
    }
    if fs::rename(staged, live).is_err() {
        if !live.exists() {
            let _ = fs::rename(&backup, live);
        }
        return Outcome::Failed;
    }
    Outcome::Repaired
}

async fn repair_at(agent: &AcpAgentDescriptor, root: &Path, pkg: &str, key: &str) -> Outcome {
    let live = root.join(key);
    let Ok(lock) = fs::File::options()
        .create(true)
        // LockFileEx needs a read/write handle, not just FILE_APPEND_DATA.
        .read(true)
        .write(true)
        .truncate(false)
        .open(root.join(format!(".omt-{key}.lock")))
    else {
        return Outcome::Failed;
    };
    if let Err(err) = fs2::FileExt::try_lock_exclusive(&lock) {
        return if err.raw_os_error() == fs2::lock_contended_error().raw_os_error() {
            Outcome::Busy
        } else {
            Outcome::Failed
        };
    }
    if incomplete(&live, pkg) != Some(true) {
        return Outcome::Unconfirmed;
    }
    let Ok(stage) = tempfile::Builder::new()
        .prefix(".omt-repair-")
        .tempdir_in(root)
    else {
        return Outcome::Failed;
    };
    // Share npm's content-addressed tarballs, never the extracted _npx tree.
    // Removing the temporary directory unlinks the link, not its target.
    #[cfg(unix)]
    if let Some(cache) = root.parent().map(|parent| parent.join("_cacache"))
        && cache.is_dir()
    {
        let _ = std::os::unix::fs::symlink(cache, stage.path().join("_cacache"));
    }
    if initialize(agent, stage.path()).await.is_none() {
        return Outcome::Failed;
    }
    publish(&live, &stage.path().join("_npx").join(key), pkg)
}

pub(crate) async fn repair(id: &str) -> Outcome {
    let Ok(agent) = resolve_agent(id) else {
        return Outcome::Unsupported;
    };
    let Some((pkg, key)) = target(&agent) else {
        return Outcome::Unsupported;
    };
    tokio::time::timeout(Duration::from_secs(120), async {
        let Some(root) = cache_root().await else {
            return Outcome::Unsupported;
        };
        repair_at(&agent, &root, pkg, key).await
    })
    .await
    .unwrap_or(Outcome::Failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PKG: &str = "@agentclientprotocol/claude-agent-acp";
    const KEY: &str = "d820eb7d96bc2600";

    fn agent() -> AcpAgentDescriptor {
        AcpAgentDescriptor {
            id: "claude".into(),
            name: "Claude Code".into(),
            command: "npx".into(),
            args: vec!["-y".into(), PKG.into()],
            source: "adapter".into(),
            env: HashMap::new(),
            available: true,
            install_hint: String::new(),
        }
    }

    #[test]
    fn cold_builtin_installs_and_repairs_revalidate_npm_metadata() {
        for (id, pkg) in [("codex", "@agentclientprotocol/codex-acp"), ("claude", PKG), ("pi", "@openma/pi-acp")] {
            let mut a = agent();
            a.id = id.into();
            a.args[1] = pkg.into();
            let cmd = agent_command_with_options(&a, &HashMap::new(), Path::new("."), false, false).unwrap();
            let env: HashMap<_, _> = cmd.as_std().get_envs().collect();
            assert_eq!(env[std::ffi::OsStr::new("npm_config_prefer_online")], Some(std::ffi::OsStr::new("true")));
            assert_eq!(env[std::ffi::OsStr::new("npm_config_prefer_offline")], Some(std::ffi::OsStr::new("false")));
        }
    }

    fn fixture(path: &Path, complete: bool) {
        let adapter = format!("node_modules/{PKG}");
        let dep = "node_modules/@modelcontextprotocol/sdk/node_modules/ajv";
        fs::create_dir_all(path.join(&adapter)).unwrap();
        fs::create_dir_all(path.join(dep)).unwrap();
        fs::write(
            path.join("package.json"),
            json!({"_npx":{"packages":[PKG]}}).to_string(),
        )
        .unwrap();
        fs::write(path.join("package-lock.json"),json!({"packages":{
            (&adapter):{"version":"0.16.2"}, (dep):{}, "node_modules/darwin-only":{"optional":true}
        }}).to_string()).unwrap();
        fs::write(path.join(adapter).join("package.json"), "{}").unwrap();
        if complete {
            fs::write(path.join(dep).join("package.json"), "{}").unwrap();
        }
    }

    #[test]
    fn reject_custom_agents_and_unrelated_cache() {
        let mut a = agent();
        assert_eq!(target(&a), Some((PKG, KEY)));
        a.source = "custom".into();
        assert_eq!(target(&a), None);
        a.source = "adapter".into();
        a.args[1] = "other".into();
        assert_eq!(target(&a), None);
        let tmp = tempfile::tempdir().unwrap();
        fixture(tmp.path(), false);
        assert_eq!(incomplete(tmp.path(), "other"), None);
        assert_eq!(incomplete(tmp.path(), PKG), Some(true));
        fs::write(tmp.path().join("concurrency.lock"), "").unwrap();
        assert_eq!(incomplete(tmp.path(), PKG), None);
    }

    #[test]
    fn cached_direct_launch_uses_node_when_complete_and_skips_incomplete() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let dir = root.join(KEY);
        fixture(&dir, false);
        let pkg_dir = dir.join("node_modules").join(PKG);
        fs::create_dir_all(pkg_dir.join("dist")).unwrap();
        fs::write(pkg_dir.join("dist/index.js"), "console.log('ok');").unwrap();
        fs::write(
            pkg_dir.join("package.json"),
            json!({"name": PKG, "bin": {"claude-agent-acp": "./dist/index.js"}}).to_string(),
        )
        .unwrap();

        let a = agent();
        let fake_node = PathBuf::from("/usr/bin/node");
        // Incomplete cache must NOT use direct launch.
        assert_eq!(cached_direct_launch_in(&a, root, fake_node.clone()), None);

        // Complete cache launches directly via node <entry>.
        fixture(&dir, true);
        fs::write(
            pkg_dir.join("package.json"),
            json!({"name": PKG, "bin": {"claude-agent-acp": "./dist/index.js"}}).to_string(),
        )
        .unwrap();
        let launched = cached_direct_launch_in(&a, root, fake_node.clone())
            .expect("complete cache should resolve direct node launch");
        assert_eq!(launched.0, fake_node);
        assert_eq!(
            launched.1,
            vec![pkg_dir.join("dist").join("index.js").to_string_lossy().into_owned()]
        );

        // Traversal in package.json bin is rejected.
        fs::write(
            pkg_dir.join("package.json"),
            json!({"name": PKG, "bin": {"claude-agent-acp": "../escape.js"}}).to_string(),
        )
        .unwrap();
        assert_eq!(cached_direct_launch_in(&a, root, fake_node), None);
    }

    #[test]
    fn recheck_after_download_and_keep_backup() {
        let tmp = tempfile::tempdir().unwrap();
        let live = tmp.path().join(KEY);
        let stage = tmp.path().join("stage");
        fixture(&live, false);
        fixture(&stage, false);
        assert_eq!(publish(&live, &stage, PKG), Outcome::Failed);
        fixture(&stage, true);
        fixture(&live, true);
        assert_eq!(publish(&live, &stage, PKG), Outcome::Unconfirmed);
        assert!(stage.exists());
        let broken = tmp.path().join("broken");
        fixture(&broken, false);
        assert_eq!(publish(&broken, &stage, PKG), Outcome::Repaired);
        assert_eq!(incomplete(&broken, PKG), Some(false));
        assert!(
            fs::read_dir(tmp.path())
                .unwrap()
                .flatten()
                .any(|b| incomplete(&b.path().join("broken"), PKG) == Some(true))
        );
    }

    #[tokio::test]
    async fn failed_probe_and_concurrent_repair_preserve_original() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fixture(&root.join(KEY), false);
        let mut a = agent();
        a.command = root.join("missing-npx").to_string_lossy().into_owned();
        let lock = fs::File::create(root.join(format!(".omt-{KEY}.lock"))).unwrap();
        fs2::FileExt::try_lock_exclusive(&lock).unwrap();
        assert_eq!(repair_at(&a, root, PKG, KEY).await, Outcome::Busy);
        drop(lock);
        assert_eq!(repair_at(&a, root, PKG, KEY).await, Outcome::Failed);
        assert_eq!(incomplete(&root.join(KEY), PKG), Some(true));
    }

    #[test]
    fn claude_agent_acp_does_not_force_host_claude_executable_and_parses_effort_and_quota() {
        // New `@agentclientprotocol/claude-agent-acp` bundles a newer Claude CLI
        // and must NOT have `CLAUDE_CODE_EXECUTABLE` forced onto a potentially older host `claude`.
        let new_npx = agent();
        let cmd_new_npx =
            agent_command_with_options(&new_npx, &HashMap::new(), Path::new("."), false, false)
                .unwrap();
        let env_new_npx: HashMap<_, _> = cmd_new_npx.as_std().get_envs().collect();
        assert!(!env_new_npx.contains_key(std::ffi::OsStr::new("CLAUDE_CODE_EXECUTABLE")));

        let new_native = AcpAgentDescriptor {
            id: "claude".into(),
            name: "Claude Code".into(),
            command: "/usr/local/bin/claude-agent-acp".into(),
            args: Vec::new(),
            source: "native".into(),
            env: HashMap::new(),
            available: true,
            install_hint: String::new(),
        };
        let cmd_new_native =
            agent_command_with_options(&new_native, &HashMap::new(), Path::new("."), false, false)
                .unwrap();
        let env_new_native: HashMap<_, _> = cmd_new_native.as_std().get_envs().collect();
        assert!(!env_new_native.contains_key(std::ffi::OsStr::new("CLAUDE_CODE_EXECUTABLE")));

        // `thought_level_config_value` recognizes both new `id: "effort"` (`category: "thought_level"`)
        // and legacy `id: "thought_level"`, while skipping the `"default"` sentinel.
        let new_opts = json!([
            { "id": "effort", "category": "thought_level", "currentValue": "high" }
        ]);
        assert_eq!(super::super::thought_level_config_value(Some(&new_opts)), Some("high"));

        let default_opts = json!([
            { "id": "effort", "category": "thought_level", "currentValue": "default" }
        ]);
        assert_eq!(super::super::thought_level_config_value(Some(&default_opts)), None);

        let legacy_opts = json!([
            { "id": "thought_level", "category": "thought_level", "currentValue": "max" }
        ]);
        assert_eq!(super::super::thought_level_config_value(Some(&legacy_opts)), Some("max"));

        // `parse_quota_capability` matches ACP `agentCapabilities.quota`.
        assert!(super::super::parse_quota_capability(Some(&json!({ "quota": {} }))));
        assert!(!super::super::parse_quota_capability(Some(&json!({ "quota": false }))));
        assert!(!super::super::parse_quota_capability(Some(&json!({}))));
    }

    #[tokio::test]
    #[ignore = "requires npm registry access and Node.js"]
    async fn real_npx_initialize_in_disposable_cache() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("_npx");
        // Reuse only the normal content-addressed cache. The install and backup
        // must stay in the disposable directory, even in offline mode.
        #[cfg(unix)]
        if let Some(cache) = cache_root()
            .await
            .and_then(|p| p.parent().map(|d| d.join("_cacache")))
            && cache.is_dir()
        {
            std::os::unix::fs::symlink(cache, tmp.path().join("_cacache")).unwrap();
        }
        fs::create_dir_all(tmp.path().join("_cacache")).unwrap();
        fixture(&root.join(KEY), false);
        let mut a = agent();
        a.command = crate::acp_registry::find_executable("npx")
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(120), repair_at(&a, &root, PKG, KEY))
                .await
                .unwrap(),
            Outcome::Repaired
        );
        assert_eq!(incomplete(&root.join(KEY), PKG), Some(false));
        #[cfg(unix)]
        {
            a.env.insert("npm_config_offline".into(), "true".into());
            assert!(initialize(&a, tmp.path()).await.is_some());
        }
    }
}

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use omt_common::acp_agents::{ALL_BUILTIN_ACP_AGENTS, BuiltinAcpAgent};
use serde::{Deserialize, Serialize};

const DISCOVERY_CACHE_TTL: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AcpAgentDescriptor {
    pub id: String,
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub env: HashMap<String, String>,
    pub available: bool,
    /// `"native"` | `"adapter"` | `"custom"`
    pub source: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub install_hint: String,
}

/// Sanitized agent metadata safe to expose in `CatalogPage.acp_agents`
/// (omits `command`, `args`, and `env` so custom credentials never leave the device).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AcpAgentPublicInfo {
    pub id: String,
    pub name: String,
    pub available: bool,
    pub source: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub install_hint: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub adapter_upgrade_recommended: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub adapter_upgrade_hint: String,
}

fn parse_major_minor_patch(ver: &str) -> Option<(u64, u64, u64)> {
    let core = ver.trim().trim_start_matches('v').split('-').next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    Some((major, minor, patch))
}

fn read_adapter_package_version(adapter: &Path, pkg_name: &str) -> Option<String> {
    let canonical = adapter.canonicalize().ok();
    let pkg_json = [canonical.as_deref(), Some(adapter)]
        .into_iter()
        .flatten()
        .flat_map(Path::ancestors)
        .find_map(|dir| {
            let direct = dir.join("package.json");
            if direct.is_file()
                && let Ok(raw) = std::fs::read_to_string(&direct)
                && let Ok(doc) = serde_json::from_str::<serde_json::Value>(&raw)
                && doc.get("name").and_then(|v| v.as_str()) == Some(pkg_name)
            {
                return doc
                    .get("version")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
            }
            let modules = if dir.file_name().is_some_and(|part| part == "node_modules") {
                dir.to_path_buf()
            } else {
                dir.join("node_modules")
            };
            let nested = modules.join(pkg_name).join("package.json");
            if nested.is_file()
                && let Ok(raw) = std::fs::read_to_string(&nested)
                && let Ok(doc) = serde_json::from_str::<serde_json::Value>(&raw)
                && doc.get("name").and_then(|v| v.as_str()) == Some(pkg_name)
            {
                return doc
                    .get("version")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
            }
            None
        });
    pkg_json
}

fn read_cached_npx_package_version(key: &str, pkg_name: &str) -> Option<String> {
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
                std::env::home_dir().map(|h| h.join(".npm"))
            }
        })?;
    let pkg_json = base
        .join("_npx")
        .join(key)
        .join("node_modules")
        .join(pkg_name)
        .join("package.json");
    if !pkg_json.is_file() {
        return None;
    }
    let raw = std::fs::read_to_string(&pkg_json).ok()?;
    let doc = serde_json::from_str::<serde_json::Value>(&raw).ok()?;
    if doc.get("name").and_then(|v| v.as_str()) != Some(pkg_name) {
        return None;
    }
    doc.get("version")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

pub(crate) const MIN_CODEX_ACP_VERSION: (u64, u64, u64) = (2, 18, 0);
pub(crate) const MIN_PI_ACP_VERSION: (u64, u64, u64) = (0, 1, 9);

impl AcpAgentDescriptor {
    /// Returns `true` when this descriptor resolves to a deprecated or outdated
    /// ACP adapter binary/package that should be upgraded to unlock full capabilities.
    pub(crate) fn is_legacy_adapter(&self) -> bool {
        self.legacy_adapter_metadata().is_some()
    }

    pub(crate) fn legacy_adapter_metadata(&self) -> Option<(&'static str, &'static str, String)> {
        match self.id.as_str() {
            "claude" => {
                let is_old = Path::new(&self.command)
                    .file_stem()
                    .is_some_and(|s| s.eq_ignore_ascii_case(OsStr::new("claude-code-acp")))
                    || self
                        .args
                        .iter()
                        .any(|a| a.contains("@zed-industries/claude-code-acp"));
                is_old.then(|| {
                    let ver = read_adapter_package_version(
                        Path::new(&self.command),
                        "@zed-industries/claude-code-acp",
                    )
                    .unwrap_or_default();
                    (
                        "@zed-industries/claude-code-acp",
                        "@agentclientprotocol/claude-agent-acp",
                        ver,
                    )
                })
            }
            "codex" => {
                if self.source == "native" || self.source == "custom" {
                    if let Some(ver) = read_adapter_package_version(
                        Path::new(&self.command),
                        "@zed-industries/codex-acp",
                    ) {
                        return Some((
                            "@zed-industries/codex-acp",
                            "@agentclientprotocol/codex-acp",
                            ver,
                        ));
                    }
                    let ver = read_adapter_package_version(
                        Path::new(&self.command),
                        "@agentclientprotocol/codex-acp",
                    )?;
                    let parsed = parse_major_minor_patch(&ver)?;
                    return (parsed < MIN_CODEX_ACP_VERSION).then_some((
                        "@agentclientprotocol/codex-acp",
                        "@agentclientprotocol/codex-acp",
                        ver,
                    ));
                }
                if self.source == "adapter" {
                    let ver = read_cached_npx_package_version(
                        "4877722a062902ce",
                        "@agentclientprotocol/codex-acp",
                    )?;
                    let parsed = parse_major_minor_patch(&ver)?;
                    return (parsed < MIN_CODEX_ACP_VERSION).then_some((
                        "@agentclientprotocol/codex-acp",
                        "@agentclientprotocol/codex-acp",
                        ver,
                    ));
                }
                None
            }
            "pi" => {
                if self.source == "native" || self.source == "custom" {
                    let stem_is_legacy = Path::new(&self.command)
                        .file_stem()
                        .is_some_and(|s| s.eq_ignore_ascii_case(OsStr::new("pi-acp")));
                    if stem_is_legacy {
                        let ver = read_adapter_package_version(Path::new(&self.command), "pi-acp")
                            .unwrap_or_default();
                        return Some(("pi-acp", "@openma/pi-acp", ver));
                    }
                    let ver =
                        read_adapter_package_version(Path::new(&self.command), "@openma/pi-acp")?;
                    let parsed = parse_major_minor_patch(&ver)?;
                    return (parsed < MIN_PI_ACP_VERSION).then_some((
                        "@openma/pi-acp",
                        "@openma/pi-acp",
                        ver,
                    ));
                }
                if self.source == "adapter" {
                    let ver =
                        read_cached_npx_package_version("1838d32e444bd871", "@openma/pi-acp")?;
                    let parsed = parse_major_minor_patch(&ver)?;
                    return (parsed < MIN_PI_ACP_VERSION).then_some((
                        "@openma/pi-acp",
                        "@openma/pi-acp",
                        ver,
                    ));
                }
                None
            }
            _ => None,
        }
    }

    pub(crate) fn to_public(&self) -> AcpAgentPublicInfo {
        let upgrade_meta = self.available.then(|| self.legacy_adapter_metadata()).flatten();
        let upgrade_recommended = upgrade_meta.is_some();
        let upgrade_hint = upgrade_meta
            .map(|(_, recommended, _)| format!("npm i -g {recommended}"))
            .unwrap_or_default();
        AcpAgentPublicInfo {
            id: self.id.clone(),
            name: self.name.clone(),
            available: self.available,
            source: self.source.clone(),
            install_hint: self.install_hint.clone(),
            adapter_upgrade_recommended: upgrade_recommended,
            adapter_upgrade_hint: upgrade_hint,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
struct CustomAgentEntry {
    id: String,
    name: String,
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: HashMap<String, String>,
}

struct CachedDiscovery {
    at: Instant,
    agents: Vec<AcpAgentDescriptor>,
}

static DISCOVERY_CACHE: OnceLock<Mutex<Option<CachedDiscovery>>> = OnceLock::new();

pub(crate) fn default_acp_agents_config_path() -> PathBuf {
    omtc_lib::config::ClientConfig::default_config_path().with_file_name("acp-agents.json")
}

/// Parse a leading semver triple (`v22.14.0` or `22.14.0`) for sorting nvm/fnm versions.
#[cfg(unix)]
fn parse_node_semver(name: &str) -> Option<(u64, u64, u64)> {
    let trimmed = name.trim().strip_prefix('v').unwrap_or(name.trim());
    let mut parts = trimmed.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts
        .next()
        .and_then(|p| p.split('-').next())
        .and_then(|p| p.parse::<u64>().ok())
        .unwrap_or(0);
    let patch = parts
        .next()
        .and_then(|p| p.split('-').next())
        .and_then(|p| p.parse::<u64>().ok())
        .unwrap_or(0);
    Some((major, minor, patch))
}

#[cfg(unix)]
fn resolve_nvm_alias_target(nvm_dir: &Path, start: &str) -> Option<String> {
    let mut cur = start.trim().to_string();
    for _ in 0..8 {
        if cur.is_empty() {
            return None;
        }
        let alias_file = nvm_dir.join("alias").join(&cur);
        if alias_file.is_file()
            && let Ok(next) = std::fs::read_to_string(&alias_file)
        {
            let next = next.trim();
            if !next.is_empty() && next != cur {
                cur = next.to_string();
                continue;
            }
        }
        if cur == "lts/*" {
            let lts_dir = nvm_dir.join("alias").join("lts");
            if let Ok(rd) = std::fs::read_dir(&lts_dir) {
                let mut lts_names: Vec<String> = rd
                    .flatten()
                    .filter(|e| e.path().is_file())
                    .filter_map(|e| e.file_name().into_string().ok())
                    .filter(|n| n != "*")
                    .collect();
                lts_names.sort();
                if let Some(latest_lts) = lts_names.pop() {
                    cur = format!("lts/{latest_lts}");
                    continue;
                }
            }
        }
        return Some(cur);
    }
    Some(cur)
}

#[cfg(unix)]
fn collect_nvm_bin_dirs(nvm_dir: &Path) -> Vec<PathBuf> {
    let versions_dir = nvm_dir.join("versions").join("node");
    let Ok(rd) = std::fs::read_dir(&versions_dir) else {
        return Vec::new();
    };
    let mut installed: Vec<(String, PathBuf)> = rd
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let bin = entry.path().join("bin");
            bin.is_dir().then_some((name, bin))
        })
        .collect();
    if installed.is_empty() {
        return Vec::new();
    }
    installed.sort_by(|a, b| {
        let va = parse_node_semver(&a.0);
        let vb = parse_node_semver(&b.0);
        vb.cmp(&va).then_with(|| b.0.cmp(&a.0))
    });

    let mut out = Vec::with_capacity(installed.len());
    if let Some(default_spec) = resolve_nvm_alias_target(nvm_dir, "default") {
        let normalized = default_spec.trim();
        let wanted_prefix = if normalized.eq_ignore_ascii_case("node")
            || normalized.eq_ignore_ascii_case("stable")
        {
            None
        } else if normalized.starts_with('v') {
            Some(normalized.to_string())
        } else if normalized
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit())
        {
            Some(format!("v{normalized}"))
        } else {
            None
        };
        let default_idx = match wanted_prefix.as_deref() {
            None => Some(0),
            Some(prefix) => installed
                .iter()
                .position(|(name, _)| name == prefix)
                .or_else(|| {
                    let dot_prefix = format!("{prefix}.");
                    installed
                        .iter()
                        .position(|(name, _)| name.starts_with(&dot_prefix))
                }),
        };
        if let Some(idx) = default_idx {
            out.push(installed[idx].1.clone());
        }
    }
    for (_, bin) in installed {
        if !out.contains(&bin) {
            out.push(bin);
        }
    }
    out
}

#[cfg(unix)]
fn collect_fnm_bin_dirs(fnm_dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let default_bin = fnm_dir
        .join("aliases")
        .join("default")
        .join("installation")
        .join("bin");
    if default_bin.is_dir() {
        out.push(default_bin);
    }
    let versions_dir = fnm_dir.join("node-versions");
    if let Ok(rd) = std::fs::read_dir(&versions_dir) {
        let mut installed: Vec<(String, PathBuf)> = rd
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                let bin = entry.path().join("installation").join("bin");
                bin.is_dir().then_some((name, bin))
            })
            .collect();
        installed.sort_by(|a, b| {
            let va = parse_node_semver(&a.0);
            let vb = parse_node_semver(&b.0);
            vb.cmp(&va).then_with(|| b.0.cmp(&a.0))
        });
        for (_, bin) in installed {
            if !out.contains(&bin) {
                out.push(bin);
            }
        }
    }
    out
}

#[cfg(unix)]
fn cached_login_shell_path() -> &'static [PathBuf] {
    static LOGIN_SHELL_PATH: OnceLock<Vec<PathBuf>> = OnceLock::new();
    LOGIN_SHELL_PATH
        .get_or_init(|| probe_login_shell_path().unwrap_or_default())
        .as_slice()
}

#[cfg(unix)]
fn probe_login_shell_path() -> Option<Vec<PathBuf>> {
    let raw_path = probe_shell("-lc", "printf '__OMT_ENV_BEGIN__%s__OMT_ENV_END__' \"$PATH\"")?;
    Some(
        std::env::split_paths(OsStr::new(&raw_path))
            .filter(|p| !p.as_os_str().is_empty())
            .collect(),
    )
}

#[cfg(unix)]
pub(crate) fn probe_shell(flag: &str, script: &str) -> Option<String> {
    use std::process::{Command, Stdio};
    const BEGIN: &str = "__OMT_ENV_BEGIN__";
    const END: &str = "__OMT_ENV_END__";
    const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

    let mut shell = std::env::var("SHELL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && Path::new(s).is_file())
        .or_else(|| {
            let candidates: &[&str] = if cfg!(target_os = "macos") {
                &["/bin/zsh", "/bin/bash", "/bin/sh"]
            } else {
                &["/bin/bash", "/bin/zsh", "/bin/sh"]
            };
            candidates
                .iter()
                .find(|p| Path::new(p).is_file())
                .map(|p| (*p).to_string())
        })?;
    if flag == "-ic" && shell.ends_with("/sh") && Path::new("/bin/bash").is_file() {
        shell = "/bin/bash".into();
    }
    let mut child = Command::new(&shell)
        .current_dir(std::env::home_dir()?)
        .args([flag, script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + PROBE_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let output = child.wait_with_output().ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let start = stdout.find(BEGIN)? + BEGIN.len();
    let rest = &stdout[start..];
    let end = rest.find(END)?;
    (end > 0).then(|| rest[..end].to_owned())
}

pub(crate) fn builtin_env(agent: &str) -> HashMap<String, String> {
    load_agent_config(&default_acp_agents_config_path()).builtin_env.remove(agent).unwrap_or_default()
}

fn push_unique_dir(dirs: &mut Vec<PathBuf>, seen: &mut HashSet<PathBuf>, dir: PathBuf) {
    if !dir.as_os_str().is_empty() && seen.insert(dir.clone()) {
        dirs.push(dir);
    }
}

fn push_unique_existing_dir(dirs: &mut Vec<PathBuf>, seen: &mut HashSet<PathBuf>, dir: PathBuf) {
    if dir.is_dir() {
        push_unique_dir(dirs, seen, dir);
    }
}

fn effective_agent_path_for(
    base_path: Option<&OsStr>,
    home: Option<&Path>,
    nvm_dir_env: Option<&Path>,
    include_login_shell: bool,
) -> OsString {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();

    if let Some(base) = base_path {
        for dir in std::env::split_paths(base) {
            push_unique_dir(&mut dirs, &mut seen, dir);
        }
    }

    #[cfg(unix)]
    {
        if include_login_shell {
            for dir in cached_login_shell_path() {
                push_unique_existing_dir(&mut dirs, &mut seen, dir.clone());
            }
        }

        let resolved_nvm = nvm_dir_env
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .or_else(|| home.map(|h| h.join(".nvm")));
        if let Some(nvm_dir) = resolved_nvm {
            for bin in collect_nvm_bin_dirs(&nvm_dir) {
                push_unique_existing_dir(&mut dirs, &mut seen, bin);
            }
        }

        if let Some(h) = home {
            let mut fnm_roots = Vec::new();
            if let Some(env_fnm) = std::env::var_os("FNM_DIR").filter(|v| !v.is_empty()) {
                fnm_roots.push(PathBuf::from(env_fnm));
            }
            fnm_roots.push(h.join(".local/share/fnm"));
            fnm_roots.push(h.join(".fnm"));
            #[cfg(target_os = "macos")]
            fnm_roots.push(h.join("Library/Application Support/fnm"));
            for fnm_root in fnm_roots {
                for bin in collect_fnm_bin_dirs(&fnm_root) {
                    push_unique_existing_dir(&mut dirs, &mut seen, bin);
                }
            }

            for rel in [
                ".local/bin",
                ".opencode/bin",
                ".claude/local",
                ".antigravity/antigravity/bin",
                ".qoder/bin",
                ".volta/bin",
                ".local/share/mise/shims",
                ".asdf/shims",
                ".bun/bin",
                ".cargo/bin",
                ".npm-global/bin",
                ".pnpm",
                ".local/share/pnpm",
                ".yarn/bin",
                "bin",
            ] {
                push_unique_existing_dir(&mut dirs, &mut seen, h.join(rel));
            }
            #[cfg(target_os = "macos")]
            push_unique_existing_dir(&mut dirs, &mut seen, h.join("Library/pnpm"));
        }

        for sys_dir in [
            "/opt/homebrew/bin",
            "/opt/homebrew/sbin",
            "/usr/local/bin",
            "/home/linuxbrew/.linuxbrew/bin",
            "/snap/bin",
        ] {
            push_unique_existing_dir(&mut dirs, &mut seen, PathBuf::from(sys_dir));
        }
    }

    #[cfg(windows)]
    {
        let _ = (nvm_dir_env, include_login_shell);
        if let Some(appdata) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
            push_unique_existing_dir(&mut dirs, &mut seen, PathBuf::from(appdata).join("npm"));
        }
        if let Some(nvm_sym) = std::env::var_os("NVM_SYMLINK").filter(|v| !v.is_empty()) {
            push_unique_existing_dir(&mut dirs, &mut seen, PathBuf::from(nvm_sym));
        }
        if let Some(h) = home {
            for rel in [".local\\bin", ".cargo\\bin", ".volta\\bin", ".bun\\bin"] {
                push_unique_existing_dir(&mut dirs, &mut seen, h.join(rel));
            }
        }
    }

    std::env::join_paths(&dirs)
        .unwrap_or_else(|_| base_path.map(OsStr::to_os_string).unwrap_or_default())
}

/// Build the effective `PATH` for discovering and spawning ACP agents.
/// Preserves the process `PATH` first and appends user toolchain directories
/// (login shell, nvm, fnm, volta, mise, asdf, bun, cargo, ~/.local/bin,
/// ~/.opencode/bin, Homebrew, etc.) so daemons launched by cron/systemd/launchd
/// still detect and run user-installed agents and `#!/usr/bin/env node` shims.
pub(crate) fn effective_agent_path() -> OsString {
    let base = std::env::var_os("PATH");
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let nvm_dir = std::env::var_os("NVM_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    effective_agent_path_for(
        base.as_deref(),
        home.as_deref(),
        nvm_dir.as_deref(),
        !cfg!(test),
    )
}

/// Find an executable in the effective agent `PATH` (or verify an explicit path).
pub(crate) fn find_executable(program: &str) -> Option<PathBuf> {
    let path_var = effective_agent_path();
    find_executable_in_path(program, &path_var)
}

fn is_node_runtime_or_shim(path: &Path) -> bool {
    if let Some(stem) = path.file_stem().and_then(OsStr::to_str)
        && matches!(
            stem.to_ascii_lowercase().as_str(),
            "node" | "npm" | "npx"
        )
    {
        return true;
    }
    #[cfg(windows)]
    {
        if path.extension().and_then(OsStr::to_str).is_some_and(|ext| {
            ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat")
        }) {
            return true;
        }
    }
    #[cfg(unix)]
    {
        use std::io::Read;
        if let Ok(mut file) = std::fs::File::open(path) {
            let mut buf = [0u8; 128];
            if let Ok(n) = file.read(&mut buf) {
                let first_line = buf[..n].split(|&b| b == b'\n' || b == b'\r').next().unwrap_or(&[]);
                if first_line.starts_with(b"#!")
                    && let Ok(shebang) = std::str::from_utf8(first_line)
                    && shebang.to_ascii_lowercase().contains("node")
                {
                    return true;
                }
            }
        }
    }
    false
}

/// Build the `PATH` for spawning `program`: when `program` is a Node runtime or
/// `#!/usr/bin/env node` shim installed alongside its own co-located `node`
/// binary (such as `~/.npm-global/bin` provisioned by `npm.sh`, or an nvm/fnm
/// version directory), prepend that directory so the shim and its children use
/// the matching Node version instead of an older system `/usr/bin/node`.
pub(crate) fn effective_agent_path_for_program(
    program: &Path,
    base_effective_path: &OsStr,
) -> OsString {
    let resolved = if program.components().count() > 1 {
        Some(program.to_path_buf())
    } else {
        program
            .to_str()
            .and_then(|name| find_executable_in_path(name, base_effective_path))
    };
    let Some(resolved) = resolved else {
        return base_effective_path.to_os_string();
    };
    let Some(parent) = resolved.parent() else {
        return base_effective_path.to_os_string();
    };
    if parent.as_os_str().is_empty() {
        return base_effective_path.to_os_string();
    }
    #[cfg(windows)]
    let sibling_node = parent.join("node.exe");
    #[cfg(not(windows))]
    let sibling_node = parent.join("node");

    if !is_executable_file(&sibling_node) || !is_node_runtime_or_shim(&resolved) {
        return base_effective_path.to_os_string();
    }

    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    push_unique_dir(&mut dirs, &mut seen, parent.to_path_buf());
    for dir in std::env::split_paths(base_effective_path) {
        push_unique_dir(&mut dirs, &mut seen, dir);
    }
    std::env::join_paths(&dirs).unwrap_or_else(|_| base_effective_path.to_os_string())
}

fn pi_sdk_dir(cwd: &Path, path: &OsStr) -> Option<PathBuf> {
    const PACKAGE: &str = "@earendil-works/pi-coding-agent";
    if cwd.ancestors().any(|dir| dir.join("node_modules").join(PACKAGE).join("package.json").is_file()) {
        return None;
    }
    let pi = find_executable_in_path("pi", path)?;
    if !pi.is_absolute() {
        return None;
    }
    #[cfg(windows)]
    if pi.extension().is_some_and(|ext| ext.eq_ignore_ascii_case(OsStr::new("cmd"))) {
        let sdk = pi.parent()?.join("node_modules").join(PACKAGE);
        return sdk.join("package.json").is_file().then_some(sdk);
    }
    pi.canonicalize().ok()?.ancestors()
        .find(|dir| dir.ends_with(PACKAGE) && dir.join("package.json").is_file())
        .map(Path::to_owned)
}

pub(crate) fn configure_pi_sdk(command: &mut std::process::Command, cwd: &Path) {
    const KEY: &str = "PI_ACP_PI_PACKAGE_DIR";
    if std::env::var_os(KEY).is_some()
        || command.get_envs().any(|(k, _)| k.eq_ignore_ascii_case(OsStr::new(KEY)))
    {
        return;
    }
    // OpenMA skips the PATH installation as an implicit peer when npm installs both globally.
    let path = command.get_envs().find(|(k, _)| k.eq_ignore_ascii_case(OsStr::new("PATH")));
    if let Some((_, Some(path))) = path && let Some(dir) = pi_sdk_dir(cwd, path) {
        command.env(KEY, dir);
    }
}

fn known_adapter_packages_for_program(program: &str) -> &'static [&'static str] {
    let stem = Path::new(program)
        .file_stem()
        .and_then(OsStr::to_str)
        .unwrap_or(program);
    if stem.eq_ignore_ascii_case("codex-acp") {
        &["@agentclientprotocol/codex-acp", "@zed-industries/codex-acp"]
    } else if stem.eq_ignore_ascii_case("claude-agent-acp") {
        &["@agentclientprotocol/claude-agent-acp"]
    } else if stem.eq_ignore_ascii_case("openma-pi-acp") {
        &["@openma/pi-acp"]
    } else {
        &[]
    }
}

/// Rank an adapter candidate so that when multiple prefixes on PATH carry the
/// same npm ACP adapter (for example an outdated copy in `~/.nvm/.../bin`
/// shadowing a freshly upgraded copy in `~/.npm-global/bin`), discovery and
/// spawning always select the newest primary-package release.
fn adapter_candidate_rank(candidate: &Path, packages: &[&str]) -> (bool, Option<(u64, u64, u64)>) {
    for (idx, pkg) in packages.iter().enumerate() {
        if let Some(ver) = read_adapter_package_version(candidate, pkg) {
            return (idx == 0, parse_major_minor_patch(&ver));
        }
    }
    (false, None)
}

fn find_executable_in_path(program: &str, path_var: &OsStr) -> Option<PathBuf> {
    if program.is_empty() {
        return None;
    }
    let path = Path::new(program);
    let resolve = |candidate: PathBuf| {
        #[cfg(windows)]
        if candidate.extension().is_none() {
            // npm installs a POSIX shell script next to the Windows shim.
            return ["exe", "cmd", "bat", "com"].into_iter()
                .map(|ext| candidate.with_extension(ext))
                .find(|p| is_executable_file(p));
        }
        if !is_executable_file(&candidate) {
            return None;
        }
        // The macOS IDE installs an agy alias for its Electron launcher.
        // Keep searching PATH: a real ACP CLI may follow that alias.
        if program == "agy" && candidate.canonicalize().is_ok_and(|path|
            path.ends_with("Contents/Resources/app/bin/antigravity")
            || path.ends_with("Contents/Resources/app/bin/agy"))
        {
            return None;
        }
        Some(candidate)
    };
    if path.components().count() > 1 {
        return resolve(path.to_owned());
    }
    let adapter_pkgs = known_adapter_packages_for_program(program);
    if adapter_pkgs.is_empty() {
        return std::env::split_paths(path_var).find_map(|dir| resolve(dir.join(program)));
    }
    let mut best: Option<(PathBuf, (bool, Option<(u64, u64, u64)>))> = None;
    let mut seen = HashSet::new();
    for dir in std::env::split_paths(path_var) {
        let Some(found) = resolve(dir.join(program)) else {
            continue;
        };
        if !seen.insert(found.clone()) {
            continue;
        }
        let rank = adapter_candidate_rank(&found, adapter_pkgs);
        match &best {
            None => best = Some((found, rank)),
            Some((_, best_rank)) if rank > *best_rank => best = Some((found, rank)),
            _ => {}
        }
    }
    best.map(|(path, _)| path)
}

fn bundled_codex_entry_for_adapter(adapter: &Path) -> Option<PathBuf> {
    let canonical = adapter.canonicalize().ok();
    [canonical.as_deref(), Some(adapter)]
        .into_iter()
        .flatten()
        .flat_map(Path::ancestors)
        .find_map(|dir| {
            let modules = if dir.file_name().is_some_and(|part| part == "node_modules") {
                dir.to_path_buf()
            } else {
                dir.join("node_modules")
            };
            let entry = modules.join("@openai/codex/bin/codex.js");
            entry.is_file().then_some(entry)
        })
}

/// Point the proxy launcher at the same Codex executable the ACP adapter would use.
pub(crate) fn configure_codex_proxy_launcher(
    command: &str,
    launch_envs: &[&HashMap<String, String>],
    proxy_env: &mut HashMap<String, String>,
) -> Result<(), String> {
    if !proxy_env.contains_key("CODEX_PATH") {
        return Ok(());
    }

    // A configured empty CODEX_PATH still requests the adapter's bundled CLI.
    let explicit = launch_envs
        .iter()
        .find_map(|env| {
            let configured = env.get("CODEX_PATH");
            #[cfg(windows)]
            let configured = configured.or_else(|| {
                env.iter()
                    .find(|(key, _)| key.eq_ignore_ascii_case("CODEX_PATH"))
                    .map(|(_, path)| path)
            });
            configured
        })
        .cloned()
        .or_else(|| std::env::var("CODEX_PATH").ok());
    if let Some(executable) = explicit.filter(|path| !path.is_empty()) {
        #[cfg(windows)]
        if executable.contains('"') || executable.chars().any(char::is_control) {
            return Err("CODEX_PATH contains characters invalid in a Windows path".into());
        }
        proxy_env.insert("OMT_CODEX_EXECUTABLE".into(), executable);
        prepare_codex_model_catalog_for_proxy(proxy_env);
        return Ok(());
    }

    // npm installations can use @agentclientprotocol/codex-acp without a
    // globally installed Codex CLI. Locate the bundled Node entry through
    // the adapter's installation, including npm's bin symlinks and shims.
    let adapter = find_executable(command).unwrap_or_else(|| PathBuf::from(command));
    let bundled = bundled_codex_entry_for_adapter(&adapter)
        .ok_or("Cannot locate the Codex executable for the LLM proxy")?;
    let entry = bundled
        .to_str()
        .ok_or("Codex entry path is not valid UTF-8")?;
    proxy_env.insert("OMT_CODEX_JS_ENTRY".into(), entry.to_owned());
    prepare_codex_model_catalog_for_proxy(proxy_env);
    Ok(())
}

/// Codex CLI (>= 0.180) clamps `-c model_context_window=<N>` to the model's
/// catalog `context_window` (272k for unknown custom slugs). When a proxy
/// provider configures a model window > 272k, clone the binary's own embedded
/// `models.json` catalog and upsert the custom model entry with its configured
/// context window so Codex preserves built-in system instructions and honors
/// the full window.
fn prepare_codex_model_catalog_for_proxy(proxy_env: &mut HashMap<String, String>) {
    const CODEX_FALLBACK_MODEL_CONTEXT_WINDOW: u64 = 272_000;
    let Some(launcher_path) = proxy_env.get("CODEX_PATH").map(PathBuf::from) else {
        return;
    };
    let Some(launcher_dir) = launcher_path.parent() else {
        return;
    };
    let Some(raw_cfg) = proxy_env.get("CODEX_CONFIG") else {
        return;
    };
    let Ok(cfg) = serde_json::from_str::<serde_json::Value>(raw_cfg) else {
        return;
    };
    let Some(ctx) = cfg
        .get("model_context_window")
        .and_then(serde_json::Value::as_u64)
        .filter(|&n| n > CODEX_FALLBACK_MODEL_CONTEXT_WINDOW)
    else {
        return;
    };
    let Some(model_slug) = cfg
        .get("model")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return;
    };
    let compact_limit = cfg
        .get("model_auto_compact_token_limit")
        .and_then(serde_json::Value::as_u64)
        .filter(|&n| n > 0)
        .unwrap_or(ctx)
        .min(ctx);

    let Some(codex_bin) = resolve_native_codex_binary(proxy_env) else {
        return;
    };
    let Some(mut catalog) = load_codex_embedded_catalog_cached(&codex_bin) else {
        return;
    };
    let Some(models) = catalog
        .get_mut("models")
        .and_then(serde_json::Value::as_array_mut)
    else {
        return;
    };
    let Some(mut custom_entry) = models
        .iter()
        .find(|m| {
            m.get("use_responses_lite").and_then(serde_json::Value::as_bool) != Some(true)
                && m.get("tool_mode").is_none_or(serde_json::Value::is_null)
        })
        .or_else(|| models.first())
        .cloned()
    else {
        return;
    };
    let Some(obj) = custom_entry.as_object_mut() else {
        return;
    };
    obj.insert("slug".into(), serde_json::json!(model_slug));
    obj.insert("display_name".into(), serde_json::json!(model_slug));
    obj.insert("context_window".into(), serde_json::json!(ctx));
    obj.insert("max_context_window".into(), serde_json::json!(ctx));
    obj.insert("auto_compact_token_limit".into(), serde_json::json!(compact_limit));
    obj.insert("visibility".into(), serde_json::json!("list"));
    obj.insert("supported_in_api".into(), serde_json::json!(true));
    obj.insert("priority".into(), serde_json::json!(0));
    obj.insert("upgrade".into(), serde_json::Value::Null);
    obj.insert("guardian".into(), serde_json::Value::Null);
    obj.insert("auto_review_model_override".into(), serde_json::Value::Null);
    // Custom proxy models speak standard OpenAI Responses (and may bridge to
    // Anthropic Messages), never OpenAI's proprietary code_mode / responses_lite
    // (`additional_tools`) or WebSocket transport.
    obj.insert("tool_mode".into(), serde_json::Value::Null);
    obj.insert("use_responses_lite".into(), serde_json::json!(false));
    obj.insert("prefer_websockets".into(), serde_json::json!(false));
    obj.insert("multi_agent_version".into(), serde_json::Value::Null);
    obj.insert("allow_only_chatgpt_workspace_executor".into(), serde_json::json!(false));
    obj.insert("allow_only_codex_cloud_agent_orchestrator".into(), serde_json::json!(false));
    if let Some(existing) = models
        .iter_mut()
        .find(|m| m.get("slug").and_then(serde_json::Value::as_str) == Some(model_slug))
    {
        *existing = custom_entry;
    } else {
        models.insert(0, custom_entry);
    }
    // Every model in a proxy catalog (including helper slugs like
    // `codex-auto-review` used by Guardian Review) talks to `omt_proxy` over
    // standard HTTP Responses — never OpenAI WebSockets or `code_mode_only` /
    // `responses_lite` (`additional_tools`).
    for entry in models.iter_mut() {
        if let Some(m) = entry.as_object_mut() {
            m.insert("tool_mode".into(), serde_json::Value::Null);
            m.insert("use_responses_lite".into(), serde_json::json!(false));
            m.insert("prefer_websockets".into(), serde_json::json!(false));
            m.insert(
                "allow_only_chatgpt_workspace_executor".into(),
                serde_json::json!(false),
            );
            m.insert(
                "allow_only_codex_cloud_agent_orchestrator".into(),
                serde_json::json!(false),
            );
        }
    }

    let catalog_path = launcher_dir.join("model-catalog.json");
    let Ok(bytes) = serde_json::to_vec(&catalog) else {
        return;
    };
    if std::fs::write(&catalog_path, bytes).is_ok()
        && let Some(path_str) = catalog_path.to_str()
    {
        proxy_env.insert("OMT_CODEX_MODEL_CATALOG".into(), path_str.to_owned());
    }
}

fn resolve_native_codex_binary(proxy_env: &HashMap<String, String>) -> Option<PathBuf> {
    if let Some(exe) = proxy_env.get("OMT_CODEX_EXECUTABLE").filter(|s| !s.is_empty()) {
        let p = find_executable(exe).unwrap_or_else(|| PathBuf::from(exe));
        if p.is_file() {
            return Some(p);
        }
    }
    let js_entry = proxy_env.get("OMT_CODEX_JS_ENTRY").filter(|s| !s.is_empty())?;
    let js_path = std::fs::canonicalize(js_entry).unwrap_or_else(|_| PathBuf::from(js_entry));
    let codex_pkg_dir = js_path.parent()?.parent()?; // .../@openai/codex
    let mut search_scopes = Vec::new();
    if let Some(scope_dir) = codex_pkg_dir.parent() {
        search_scopes.push(scope_dir.to_path_buf()); // sibling .../@openai/codex-linux-x64
    }
    search_scopes.push(codex_pkg_dir.join("node_modules").join("@openai"));
    let bin_name = if cfg!(windows) { "codex.exe" } else { "codex" };
    for scope in search_scopes {
        let Ok(pkgs) = std::fs::read_dir(&scope) else {
            continue;
        };
        for pkg in pkgs.flatten() {
            let name = pkg.file_name();
            let name_s = name.to_string_lossy();
            if !name_s.starts_with("codex-") {
                continue;
            }
            let vendor_dir = pkg.path().join("vendor");
            let Ok(triples) = std::fs::read_dir(&vendor_dir) else {
                continue;
            };
            for triple in triples.flatten() {
                let candidate = triple.path().join("bin").join(bin_name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

fn load_codex_embedded_catalog_cached(bin_path: &Path) -> Option<serde_json::Value> {
    use std::sync::{Mutex, OnceLock};
    type CacheKey = (PathBuf, u64, u128);
    static CACHE: OnceLock<Mutex<HashMap<CacheKey, Option<serde_json::Value>>>> = OnceLock::new();

    let meta = std::fs::metadata(bin_path).ok()?;
    let len = meta.len();
    // Guard against huge unexpected files (Codex native binary is ~40-120 MB).
    if len == 0 || len > 512 * 1024 * 1024 {
        return None;
    }
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let key = (bin_path.to_path_buf(), len, mtime);
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(hit) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return hit.clone();
    }
    let parsed = extract_codex_embedded_catalog(bin_path);
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    if guard.len() >= 8 {
        guard.clear();
    }
    guard.insert(key, parsed.clone());
    parsed
}

fn extract_codex_embedded_catalog(bin_path: &Path) -> Option<serde_json::Value> {
    let bytes = std::fs::read(bin_path).ok()?;
    let needles: &[&[u8]] = &[b"{\n  \"models\": [", b"{\"models\":["];
    for needle in needles {
        let mut search_from = 0usize;
        while search_from + needle.len() <= bytes.len() {
            let rel = bytes[search_from..]
                .windows(needle.len())
                .position(|w| w == *needle);
            let Some(rel) = rel else {
                break;
            };
            let start = search_from + rel;
            let mut de = serde_json::Deserializer::from_slice(&bytes[start..])
                .into_iter::<serde_json::Value>();
            if let Some(Ok(val)) = de.next()
                && val
                    .get("models")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|arr| {
                        arr.first()
                            .and_then(|m| m.get("slug"))
                            .and_then(serde_json::Value::as_str)
                            .is_some()
                    })
            {
                return Some(val);
            }
            search_from = start + needle.len();
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[derive(Default, Deserialize)]
struct AgentConfig {
    #[serde(default)]
    agents: Vec<CustomAgentEntry>,
    #[serde(default)]
    builtin_env: HashMap<String, HashMap<String, String>>,
}

fn load_agent_config(path: &Path) -> AgentConfig {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return AgentConfig::default();
    };
    if let Ok(agents) = serde_json::from_str::<Vec<CustomAgentEntry>>(&raw) {
        return AgentConfig { agents, ..Default::default() };
    }
    serde_json::from_str(&raw).unwrap_or_else(|err| {
        tracing::warn!(%err, path = %path.display(), "ignoring invalid acp-agents.json");
        AgentConfig::default()
    })
}

fn custom_agents(entries: Vec<CustomAgentEntry>) -> Vec<AcpAgentDescriptor> {
    entries
        .into_iter()
        .filter_map(|entry| {
            let id = entry.id.trim().to_string();
            let name = entry.name.trim().to_string();
            let command = entry.command.trim().to_string();
            if id.is_empty()
                || name.is_empty()
                || command.is_empty()
                || id.len() > 64
                || !id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            {
                return None;
            }
            let resolved = find_executable(&command);
            Some(AcpAgentDescriptor {
                id,
                name,
                command: resolved
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or(command),
                args: entry.args,
                env: entry.env,
                available: resolved.is_some(),
                source: "custom".to_string(),
                install_hint: String::new(),
            })
        })
        .collect()
}

pub(crate) fn discover_agents_uncached() -> Vec<AcpAgentDescriptor> {
    discover_agents_with_config_path(&default_acp_agents_config_path())
}

fn discover_builtin_agent(
    agent: BuiltinAcpAgent,
    npx_path: Option<&Path>,
) -> Option<AcpAgentDescriptor> {
    let spec = agent.spec();
    match agent {
        BuiltinAcpAgent::Antigravity => {
            if let Some(agy) = find_executable("agy") {
                Some(AcpAgentDescriptor {
                    id: spec.id.into(),
                    name: spec.display_name.into(),
                    command: agy.to_string_lossy().into_owned(),
                    args: vec!["acp".into()],
                    env: HashMap::new(),
                    available: true,
                    source: "native".into(),
                    install_hint: String::new(),
                })
            } else {
                Some(AcpAgentDescriptor {
                    id: spec.id.into(),
                    name: spec.display_name.into(),
                    command: "agy".into(),
                    args: vec!["acp".into()],
                    env: HashMap::new(),
                    available: false,
                    source: "native".into(),
                    install_hint: "Install Antigravity CLI (`agy`)".into(),
                })
            }
        }
        BuiltinAcpAgent::Claude => {
            if let Some(bin) = find_executable("claude-agent-acp")
                .or_else(|| find_executable("claude-code-acp"))
            {
                Some(AcpAgentDescriptor {
                    id: spec.id.into(),
                    name: spec.display_name.into(),
                    command: bin.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env: HashMap::new(),
                    available: true,
                    source: "native".into(),
                    install_hint: String::new(),
                })
            } else if find_executable("claude").is_some()
                && let Some(npx) = npx_path
            {
                Some(AcpAgentDescriptor {
                    id: spec.id.into(),
                    name: spec.display_name.into(),
                    command: npx.to_string_lossy().into_owned(),
                    args: vec!["-y".into(), "@agentclientprotocol/claude-agent-acp".into()],
                    env: HashMap::new(),
                    available: true,
                    source: "adapter".into(),
                    install_hint: "npm i -g @agentclientprotocol/claude-agent-acp".into(),
                })
            } else {
                Some(AcpAgentDescriptor {
                    id: spec.id.into(),
                    name: spec.display_name.into(),
                    command: "claude-agent-acp".into(),
                    args: Vec::new(),
                    env: HashMap::new(),
                    available: false,
                    source: "adapter".into(),
                    install_hint: "Install `claude` + `npm i -g @agentclientprotocol/claude-agent-acp`"
                        .into(),
                })
            }
        }
        BuiltinAcpAgent::Codex => {
            // `@agentclientprotocol/codex-acp` ships its own matching `@openai/codex`
            // dependency and rejects older host CLIs (< minimumCodexVersion) if
            // forced via `CODEX_PATH`. Only pass host `CODEX_PATH` for standalone
            // `codex-acp` binaries that do not carry a bundled `@openai/codex`.
            let codex_cli = find_executable("codex");
            if let Some(bin) = find_executable("codex-acp") {
                let mut codex_env = HashMap::new();
                if bundled_codex_entry_for_adapter(&bin).is_none()
                    && let Some(ref cli_path) = codex_cli
                {
                    codex_env.insert("CODEX_PATH".into(), cli_path.to_string_lossy().into_owned());
                }
                Some(AcpAgentDescriptor {
                    id: spec.id.into(),
                    name: spec.display_name.into(),
                    command: bin.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env: codex_env,
                    available: true,
                    source: "native".into(),
                    install_hint: String::new(),
                })
            } else if codex_cli.is_some()
                && let Some(npx) = npx_path
            {
                Some(AcpAgentDescriptor {
                    id: spec.id.into(),
                    name: spec.display_name.into(),
                    command: npx.to_string_lossy().into_owned(),
                    args: vec!["-y".into(), "@agentclientprotocol/codex-acp".into()],
                    env: HashMap::new(),
                    available: true,
                    source: "adapter".into(),
                    install_hint: "npm i -g @agentclientprotocol/codex-acp".into(),
                })
            } else {
                Some(AcpAgentDescriptor {
                    id: spec.id.into(),
                    name: spec.display_name.into(),
                    command: "codex-acp".into(),
                    args: Vec::new(),
                    env: HashMap::new(),
                    available: false,
                    source: "adapter".into(),
                    install_hint: "Install `codex` + `npm i -g @agentclientprotocol/codex-acp`"
                        .into(),
                })
            }
        }
        BuiltinAcpAgent::Pi => {
            if let Some(bin) =
                find_executable("openma-pi-acp").or_else(|| find_executable("pi-acp"))
            {
                Some(AcpAgentDescriptor {
                    id: spec.id.into(),
                    name: spec.display_name.into(),
                    command: bin.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env: HashMap::new(),
                    available: true,
                    source: "native".into(),
                    install_hint: String::new(),
                })
            } else if find_executable("pi").is_some()
                && let Some(npx) = npx_path
            {
                Some(AcpAgentDescriptor {
                    id: spec.id.into(),
                    name: spec.display_name.into(),
                    command: npx.to_string_lossy().into_owned(),
                    args: vec!["-y".into(), "@openma/pi-acp".into()],
                    env: HashMap::new(),
                    available: true,
                    source: "adapter".into(),
                    install_hint: "npm i -g @openma/pi-acp".into(),
                })
            } else {
                Some(AcpAgentDescriptor {
                    id: spec.id.into(),
                    name: spec.display_name.into(),
                    command: "openma-pi-acp".into(),
                    args: Vec::new(),
                    env: HashMap::new(),
                    available: false,
                    source: "adapter".into(),
                    install_hint: "Install `pi` + `npm i -g @openma/pi-acp`".into(),
                })
            }
        }
        BuiltinAcpAgent::OpenCode => {
            if let Some(opencode) = find_executable("opencode") {
                Some(AcpAgentDescriptor {
                    id: spec.id.into(),
                    name: spec.display_name.into(),
                    command: opencode.to_string_lossy().into_owned(),
                    args: vec!["acp".into()],
                    env: HashMap::new(),
                    available: true,
                    source: "native".into(),
                    install_hint: String::new(),
                })
            } else {
                Some(AcpAgentDescriptor {
                    id: spec.id.into(),
                    name: spec.display_name.into(),
                    command: "opencode".into(),
                    args: vec!["acp".into()],
                    env: HashMap::new(),
                    available: false,
                    source: "native".into(),
                    install_hint:
                        "Install OpenCode (`curl -fsSL https://opencode.ai/install | bash` or `npm i -g opencode-ai`)"
                            .into(),
                })
            }
        }
        BuiltinAcpAgent::Qoder => {
            if let Some(bin) =
                find_executable("qodercli").or_else(|| find_executable("qoder"))
            {
                Some(AcpAgentDescriptor {
                    id: spec.id.into(),
                    name: spec.display_name.into(),
                    command: bin.to_string_lossy().into_owned(),
                    args: vec!["--acp".into()],
                    env: HashMap::new(),
                    available: true,
                    source: "native".into(),
                    install_hint: String::new(),
                })
            } else {
                Some(AcpAgentDescriptor {
                    id: spec.id.into(),
                    name: spec.display_name.into(),
                    command: "qodercli".into(),
                    args: vec!["--acp".into()],
                    env: HashMap::new(),
                    available: false,
                    source: "native".into(),
                    install_hint: "Install Qoder CLI (`npm i -g @qoder-ai/qodercli`)".into(),
                })
            }
        }
    }
}

pub(crate) fn discover_agents_with_config_path(config_path: &Path) -> Vec<AcpAgentDescriptor> {
    let npx_path = find_executable("npx");
    let mut agents: Vec<AcpAgentDescriptor> = ALL_BUILTIN_ACP_AGENTS
        .iter()
        .filter_map(|&agent| discover_builtin_agent(agent, npx_path.as_deref()))
        .collect();

    let mut config = load_agent_config(config_path);
    for agent in &mut agents {
        if let Some(env) = config.builtin_env.remove(&agent.id) {
            agent.env.extend(env);
        }
    }
    for custom in custom_agents(config.agents) {
        if let Some(existing) = agents.iter_mut().find(|a| a.id == custom.id) {
            *existing = custom;
        } else {
            agents.push(custom);
        }
    }

    agents
}

pub(crate) fn invalidate_discovery_cache() {
    let mut cache = DISCOVERY_CACHE
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    *cache = None;
}

pub(crate) fn refresh_installed_agent(agent: &str, adapter: bool) -> bool {
    invalidate_discovery_cache();
    let bins: &[&str] = match agent {
        "claude" => &["claude-agent-acp", "claude"],
        "codex" => &["codex-acp", "codex"],
        "pi" => &["openma-pi-acp", "pi"],
        "antigravity" => &["agy"],
        "qoder" => &["qodercli"],
        "opencode" => &["opencode"],
        _ => return false,
    };
    bins.iter().take(if adapter { 1 } else { bins.len() }).all(|bin| {
        find_executable(bin).is_some() || (*bin == "pi-acp" && find_executable("openma-pi-acp").is_some())
    })
}

pub(crate) fn installed_agent_summary(agent: &str, adapter: bool) -> Option<String> {
    let (bin_name, pkg_name) = match (agent, adapter) {
        ("claude", _) => ("claude-agent-acp", Some("@agentclientprotocol/claude-agent-acp")),
        ("codex", _) => ("codex-acp", Some("@agentclientprotocol/codex-acp")),
        ("pi", _) => ("openma-pi-acp", Some("@openma/pi-acp")),
        ("antigravity", _) => ("agy", None),
        ("qoder", _) => ("qodercli", Some("@qoder-ai/qodercli")),
        ("opencode", _) => ("opencode", None),
        _ => return None,
    };
    let path = find_executable(bin_name)?;
    if let Some(pkg) = pkg_name
        && let Some(ver) = read_adapter_package_version(&path, pkg)
    {
        return Some(format!("{pkg}@{ver}"));
    }
    Some(bin_name.to_string())
}

pub(crate) fn discover_agents_cached() -> Vec<AcpAgentDescriptor> {
    let lock = DISCOVERY_CACHE.get_or_init(|| Mutex::new(None));
    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(cached) = guard.as_ref()
        && cached.at.elapsed() < DISCOVERY_CACHE_TTL
    {
        return cached.agents.clone();
    }
    let agents = discover_agents_uncached();
    *guard = Some(CachedDiscovery {
        at: Instant::now(),
        agents: agents.clone(),
    });
    agents
}

pub(crate) fn resolve_agent(agent_id: &str) -> Result<AcpAgentDescriptor, String> {
    resolve_agent_with_config_path(agent_id, &default_acp_agents_config_path())
}

pub(crate) fn resolve_agent_with_config_path(
    agent_id: &str,
    config_path: &Path,
) -> Result<AcpAgentDescriptor, String> {
    let id = agent_id.trim();
    if id.is_empty() {
        return Err("missing ACP agent_id".into());
    }
    let agents = discover_agents_with_config_path(config_path);
    let canonical_id = BuiltinAcpAgent::from_id(id).map(BuiltinAcpAgent::id);
    let Some(agent) = agents
        .into_iter()
        .find(|a| a.id == id || canonical_id.is_some_and(|cid| a.id == cid))
    else {
        return Err(format!("unknown ACP agent '{id}'"));
    };
    if !agent.available {
        let hint = if agent.install_hint.is_empty() {
            String::new()
        } else {
            format!(" ({})", agent.install_hint)
        };
        return Err(format!(
            "ACP agent '{}' is not installed on this device{}",
            agent.name, hint
        ));
    }
    Ok(agent)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn agy_skips_ide_alias_and_finds_cli() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = tempfile::tempdir().unwrap();
        let launcher = dir.path().join("Editor.app/Contents/Resources/app/bin/antigravity");
        let cli = dir.path().join("bin/agy");
        for path in [&launcher, &cli] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        symlink(launcher, dir.path().join("agy")).unwrap();
        assert!(find_executable_in_path("agy",dir.path().as_os_str()).is_none());
        let path = std::env::join_paths([dir.path(),cli.parent().unwrap()]).unwrap();
        assert_eq!(find_executable_in_path("agy",&path),Some(cli));
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires Node.js and npm installed on the Windows rig"]
    fn windows_installed_npx_launch() {
        let path = find_executable("npx").expect("npx on PATH");
        let output = std::process::Command::new(path).arg("--version").output().unwrap();
        assert!(output.status.success(), "{:?}", output.status);
        assert!(String::from_utf8_lossy(&output.stdout).trim().starts_with(|c: char| c.is_ascii_digit()));
    }

    #[cfg(windows)]
    #[test]
    fn windows_npm_shim_launch() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Program Files").join("nodejs");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("npx"), "#!/bin/sh\n").unwrap();
        std::fs::write(root.join("npx.cmd"), "@echo %~1\r\n").unwrap();
        for name in ["npx", root.join("npx").to_str().unwrap()] {
            let program = find_executable_in_path(name, root.as_os_str()).unwrap();
            assert_eq!(program, root.join("npx.cmd"));
            let output = std::process::Command::new(program).arg("hello world").output().unwrap();
            assert!(output.status.success());
            assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "hello world");
        }
        std::fs::write(root.join("npx.exe"), "test").unwrap();
        assert_eq!(find_executable_in_path("npx", root.as_os_str()), Some(root.join("npx.exe")));
    }

    #[test]
    fn custom_acp_agents_json_overrides_and_appends() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("acp-agents.json");
        let fake_bin = dir.path().join("mock-acp").with_extension(std::env::consts::EXE_EXTENSION);
        std::fs::write(&fake_bin, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&fake_bin).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&fake_bin, perms).unwrap();
        }
        std::fs::write(
            &cfg_path,
            serde_json::json!([
                {
                    "id": "mock-agent",
                    "name": "Mock Agent",
                    "command": fake_bin.to_string_lossy(),
                    "args": ["--stdio"]
                },
                {
                    "id": "claude",
                    "name": "Claude Custom",
                    "command": fake_bin.to_string_lossy(),
                    "args": ["--custom"]
                }
            ])
            .to_string(),
        )
        .unwrap();

        let agents = discover_agents_with_config_path(&cfg_path);
        let mock = agents.iter().find(|a| a.id == "mock-agent").unwrap();
        assert!(mock.available);
        assert_eq!(mock.source, "custom");
        assert_eq!(mock.args, vec!["--stdio"]);

        let claude = agents.iter().find(|a| a.id == "claude").unwrap();
        assert_eq!(claude.name, "Claude Custom");
        assert_eq!(claude.args, vec!["--custom"]);
        assert!(claude.available);

        let resolved = resolve_agent_with_config_path("mock-agent", &cfg_path).unwrap();
        assert_eq!(resolved.name, "Mock Agent");
    }

    #[test]
    fn builtin_env_preserves_discovery_and_reloads_on_launch() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("acp-agents.json");
        let discover = || discover_agents_with_config_path(&path);
        let original = discover();
        let mut expected = original.clone();
        let codex = expected.iter_mut().find(|a| a.id == "codex").unwrap();
        let proxy = "http://proxy.example.com:3128";
        codex.env.insert("https_proxy".into(), proxy.into());

        std::fs::write(
            &path,
            serde_json::json!({"builtin_env": {
                "codex": {"https_proxy": proxy},
                "unknown": {"https_proxy": proxy}
            }}).to_string(),
        ).unwrap();
        let configured = discover();
        assert_eq!(configured, expected);
        let agent = configured.iter().find(|a| a.id == "codex").unwrap();
        let public = serde_json::to_value(agent.to_public()).unwrap();
        assert!(public.get("env").is_none());
        let command = crate::acp::agent_command_with_options(
            agent, &HashMap::new(), dir.path(), false, false,
        ).unwrap();
        assert!(command.as_std().get_envs().any(|(key, value)| {
            key == "https_proxy" && value == Some(OsStr::new(proxy))
        }));
        std::fs::remove_file(&path).unwrap();
        assert_eq!(discover(), original);
    }

    #[test]
    fn custom_command_does_not_inherit_builtin_env() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("acp-agents.json");
        std::fs::write(&path, r#"{
            "builtin_env": {"codex": {"https_proxy": "private"}},
            "agents": [{"id":"codex","name":"Custom","command":"custom-codex"}]
        }"#).unwrap();
        let agents = discover_agents_with_config_path(&path);
        let codex = agents.iter().find(|a| a.id == "codex").unwrap();
        assert_eq!(codex.source, "custom");
        assert!(codex.env.is_empty());
    }

    #[test]
    fn custom_acp_agents_rejects_bad_ids() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("acp-agents.json");
        std::fs::write(
            &cfg_path,
            r#"[{"id":"../evil","name":"Bad","command":"/bin/sh"}]"#,
        )
        .unwrap();
        let agents = discover_agents_with_config_path(&cfg_path);
        assert!(!agents.iter().any(|a| a.id == "../evil"));
    }

    #[test]
    fn qoder_is_registered_and_resolves_qodercli_and_qcoder_aliases() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("acp-agents.json");
        let agents = discover_agents_with_config_path(&cfg_path);
        let qoder = agents.iter().find(|a| a.id == "qoder").expect("qoder built-in entry");
        assert_eq!(qoder.name, "Qoder");
        assert_eq!(qoder.args, vec!["--acp"]);
        let opencode = agents
            .iter()
            .find(|a| a.id == "opencode")
            .expect("opencode built-in entry should always be discoverable");
        assert_eq!(opencode.name, "OpenCode");
        assert_eq!(opencode.args, vec!["acp"]);
        if !opencode.available {
            assert!(!opencode.install_hint.is_empty());
        }

        let fake_bin = dir.path().join("qodercli-fake").with_extension(std::env::consts::EXE_EXTENSION);
        std::fs::write(&fake_bin, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&fake_bin).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&fake_bin, perms).unwrap();
        }
        std::fs::write(
            &cfg_path,
            serde_json::json!([{
                "id": "qoder",
                "name": "Qoder",
                "command": fake_bin.to_string_lossy(),
                "args": ["--acp"]
            }])
            .to_string(),
        )
        .unwrap();
        for alias in ["qoder", "qodercli", "qcoder"] {
            let resolved = resolve_agent_with_config_path(alias, &cfg_path).unwrap();
            assert_eq!(resolved.id, "qoder");
            assert_eq!(resolved.args, vec!["--acp"]);
        }
    }

    #[cfg(unix)]
    #[test]
    fn effective_agent_path_finds_nvm_default_and_user_tool_dirs_under_minimal_cron_path() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let make_exec = |path: &Path| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "#!/bin/sh\nexit 0\n").unwrap();
            let mut perms = std::fs::metadata(path).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(path, perms).unwrap();
        };

        let nvm_v18_bin = home.join(".nvm/versions/node/v18.20.0/bin");
        let nvm_v22_bin = home.join(".nvm/versions/node/v22.14.0/bin");
        let nvm_v24_bin = home.join(".nvm/versions/node/v24.1.0/bin");
        make_exec(&nvm_v18_bin.join("codex"));
        make_exec(&nvm_v22_bin.join("codex"));
        make_exec(&nvm_v24_bin.join("node"));
        make_exec(&home.join(".opencode/bin/opencode"));

        // Configure nvm alias chain: default -> lts/jod -> v22
        let alias_dir = home.join(".nvm/alias/lts");
        std::fs::create_dir_all(&alias_dir).unwrap();
        std::fs::write(home.join(".nvm/alias/default"), "lts/jod\n").unwrap();
        std::fs::write(alias_dir.join("jod"), "v22\n").unwrap();

        let cron_path = OsStr::new("/usr/bin:/bin");
        let effective = effective_agent_path_for(Some(cron_path), Some(home), None, false);
        let split: Vec<PathBuf> = std::env::split_paths(&effective).collect();

        // Explicit base PATH stays first.
        assert_eq!(split[0], PathBuf::from("/usr/bin"));
        assert_eq!(split[1], PathBuf::from("/bin"));

        // Default nvm alias (v22.14.0) precedes higher non-default (v24.1.0) and older (v18.20.0).
        let idx_v22 = split.iter().position(|p| p == &nvm_v22_bin).expect("v22 bin present");
        let idx_v24 = split.iter().position(|p| p == &nvm_v24_bin).expect("v24 bin present");
        let idx_v18 = split.iter().position(|p| p == &nvm_v18_bin).expect("v18 bin present");
        assert!(idx_v22 < idx_v24 && idx_v24 < idx_v18);

        assert_eq!(
            find_executable_in_path("codex", &effective),
            Some(nvm_v22_bin.join("codex"))
        );
        assert_eq!(
            find_executable_in_path("opencode", &effective),
            Some(home.join(".opencode/bin/opencode"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn effective_agent_path_for_program_prepends_colocated_node_for_npm_shims() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let sys_bin = dir.path().join("usr-bin");
        let npm_global_bin = dir.path().join("home/.npm-global/bin");
        let make_exec = |path: &Path, content: &str| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
            let mut perms = std::fs::metadata(path).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(path, perms).unwrap();
        };

        make_exec(&sys_bin.join("node"), "#!/bin/sh\necho v18\n");
        make_exec(&sys_bin.join("native-tool"), "\x7fELF");
        make_exec(&npm_global_bin.join("node"), "#!/bin/sh\necho v24\n");
        make_exec(
            &npm_global_bin.join("openma-pi-acp"),
            "#!/usr/bin/env node\nconsole.log('ok');\n",
        );

        let base_path = std::env::join_paths([&sys_bin, &npm_global_bin]).unwrap();
        // Global discovery keeps sys_bin first
        assert_eq!(
            find_executable_in_path("node", &base_path),
            Some(sys_bin.join("node"))
        );

        // Spawning openma-pi-acp prepends its co-located ~/.npm-global/bin so
        // #!/usr/bin/env node resolves to the v24 node installed alongside it.
        let pi_path = effective_agent_path_for_program(
            &npm_global_bin.join("openma-pi-acp"),
            &base_path,
        );
        let pi_split: Vec<PathBuf> = std::env::split_paths(&pi_path).collect();
        assert_eq!(pi_split[0], npm_global_bin);
        assert_eq!(pi_split[1], sys_bin);
        assert_eq!(
            find_executable_in_path("node", &pi_path),
            Some(npm_global_bin.join("node"))
        );

        // Non-Node binaries keep original PATH order untouched.
        let native_path = effective_agent_path_for_program(&sys_bin.join("native-tool"), &base_path);
        assert_eq!(native_path, base_path);
    }
}

#[cfg(unix)]
#[test]
fn pi_sdk_follows_global_cli_unless_project_has_pi() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let package = "node_modules/@earendil-works/pi-coding-agent";
    let sdk = root.join("lib").join(package);
    let cli = sdk.join("dist/bundle/cli.js");
    std::fs::create_dir_all(cli.parent().unwrap()).unwrap();
    std::fs::write(sdk.join("package.json"), "{}").unwrap();
    std::fs::write(&cli, "").unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    symlink(&cli, root.join("pi")).unwrap();
    let cwd = root.join("project/app");
    assert_eq!(pi_sdk_dir(&cwd, root.as_os_str()), Some(sdk.canonicalize().unwrap()));
    let mut cmd = std::process::Command::new("openma-pi-acp");
    cmd.env("PATH", root).env("PI_ACP_PI_PACKAGE_DIR", "custom");
    configure_pi_sdk(&mut cmd, &cwd);
    assert!(cmd.get_envs().any(|(k, v)| k == "PI_ACP_PI_PACKAGE_DIR" && v == Some(OsStr::new("custom"))));
    let local = root.join("project").join(package);
    std::fs::create_dir_all(&local).unwrap();
    std::fs::write(local.join("package.json"), "{}").unwrap();
    assert_eq!(pi_sdk_dir(&cwd, root.as_os_str()), None);
}

#[test]
fn bundled_codex_entry_distinguishes_npm_adapter_from_standalone_binary() {
    let dir = tempfile::tempdir().unwrap();
    let standalone = dir.path().join("bin/codex-acp");
    std::fs::create_dir_all(standalone.parent().unwrap()).unwrap();
    std::fs::write(&standalone, "#!/bin/sh\n").unwrap();
    assert!(bundled_codex_entry_for_adapter(&standalone).is_none());

    let npm_pkg = dir.path().join("lib/node_modules/@agentclientprotocol/codex-acp/dist/index.js");
    let bundled_codex = dir.path().join("lib/node_modules/@openai/codex/bin/codex.js");
    std::fs::create_dir_all(npm_pkg.parent().unwrap()).unwrap();
    std::fs::create_dir_all(bundled_codex.parent().unwrap()).unwrap();
    std::fs::write(&npm_pkg, "console.log('acp');").unwrap();
    std::fs::write(&bundled_codex, "console.log('codex');").unwrap();
    assert_eq!(
        bundled_codex_entry_for_adapter(&npm_pkg),
        Some(bundled_codex.canonicalize().unwrap_or(bundled_codex))
    );
}

#[cfg(unix)]
#[test]
fn find_executable_prefers_newer_adapter_over_earlier_shadowed_copy_and_checks_custom_source() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    let make_install = |prefix_name: &str, version: &str| {
        let prefix = root.join(prefix_name);
        let pkg_dir = prefix.join("lib/node_modules/@agentclientprotocol/codex-acp");
        let entry = pkg_dir.join("dist/index.js");
        let bin_dir = prefix.join("bin");
        std::fs::create_dir_all(entry.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::write(
            pkg_dir.join("package.json"),
            format!(r#"{{"name":"@agentclientprotocol/codex-acp","version":"{version}"}}"#),
        )
        .unwrap();
        std::fs::write(&entry, "#!/usr/bin/env node\n").unwrap();
        std::fs::set_permissions(&entry, std::fs::Permissions::from_mode(0o755)).unwrap();
        let bin = bin_dir.join("codex-acp");
        symlink(&entry, &bin).unwrap();
        (bin_dir, bin)
    };

    let (old_dir, old_bin) = make_install("nvm", "2.15.0");
    let (new_dir, new_bin) = make_install("npm-global", "2.18.0");
    let path_var = std::env::join_paths([&old_dir, &new_dir]).unwrap();

    // Even though `nvm/bin` appears before `npm-global/bin`, the newer 2.18.0 wins.
    assert_eq!(find_executable_in_path("codex-acp", &path_var), Some(new_bin.clone()));

    // Custom acp-agents.json descriptors must still report legacy vs current accurately.
    let custom_old = AcpAgentDescriptor {
        id: "codex".into(),
        name: "Codex".into(),
        command: old_bin.to_string_lossy().into_owned(),
        args: Vec::new(),
        env: HashMap::new(),
        available: true,
        source: "custom".into(),
        install_hint: String::new(),
    };
    assert!(custom_old.is_legacy_adapter());

    let custom_new = AcpAgentDescriptor {
        command: new_bin.to_string_lossy().into_owned(),
        ..custom_old
    };
    assert!(!custom_new.is_legacy_adapter());
}

#[test]
fn codex_model_catalog_generated_from_embedded_catalog_when_ctx_exceeds_272k() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("fake-codex");
    let embedded = serde_json::json!({
        "models": [
            {
                "slug": "gpt-code-mode",
                "display_name": "GPT Code Mode",
                "tool_mode": "code_mode_only",
                "use_responses_lite": true,
                "prefer_websockets": true,
                "context_window": 272000,
                "max_context_window": 872000,
                "auto_compact_token_limit": null,
                "model_messages": { "instructions_template": "Code mode prompt" },
                "visibility": "list",
                "supported_in_api": true
            },
            {
                "slug": "gpt-standard",
                "display_name": "GPT Standard",
                "tool_mode": null,
                "use_responses_lite": false,
                "prefer_websockets": true,
                "context_window": 272000,
                "max_context_window": 272000,
                "auto_compact_token_limit": null,
                "model_messages": { "instructions_template": "Built-in Codex system prompt" },
                "visibility": "list",
                "supported_in_api": true
            }
        ]
    });
    let mut payload = b"\x7fELFfake-header-bytes".to_vec();
    payload.extend_from_slice(serde_json::to_string_pretty(&embedded).unwrap().as_bytes());
    payload.extend_from_slice(b"\x00\x00trailing-elf-data");
    std::fs::write(&bin, payload).unwrap();

    let launcher = dir.path().join("codex");
    std::fs::write(&launcher, "#!/bin/sh\n").unwrap();

    let mut proxy_env = HashMap::new();
    proxy_env.insert("CODEX_PATH".into(), launcher.to_string_lossy().into_owned());
    proxy_env.insert("OMT_CODEX_EXECUTABLE".into(), bin.to_string_lossy().into_owned());
    proxy_env.insert(
        "CODEX_CONFIG".into(),
        serde_json::json!({
            "model": "deepseek-v4.1-flash",
            "model_context_window": 1048576,
            "model_auto_compact_token_limit": 1048576
        })
        .to_string(),
    );
    prepare_codex_model_catalog_for_proxy(&mut proxy_env);

    let catalog_path = proxy_env
        .get("OMT_CODEX_MODEL_CATALOG")
        .expect("must write model-catalog.json when ctx > 272k");
    let catalog: serde_json::Value =
        serde_json::from_slice(&std::fs::read(catalog_path).unwrap()).unwrap();
    let models = catalog["models"].as_array().unwrap();
    assert_eq!(models.len(), 3, "custom model must be added alongside built-in models");
    assert_eq!(models[0]["slug"], "deepseek-v4.1-flash");
    assert_eq!(models[0]["context_window"], 1048576);
    assert_eq!(models[0]["max_context_window"], 1048576);
    assert_eq!(models[0]["auto_compact_token_limit"], 1048576);
    assert_eq!(models[0]["tool_mode"], serde_json::Value::Null);
    assert_eq!(models[0]["use_responses_lite"], false);
    assert_eq!(models[0]["prefer_websockets"], false);
    assert_eq!(
        models[0]["model_messages"]["instructions_template"],
        "Built-in Codex system prompt"
    );

    // Windows <= 272k must NOT generate a catalog override.
    let mut small_env = HashMap::new();
    small_env.insert("CODEX_PATH".into(), launcher.to_string_lossy().into_owned());
    small_env.insert("OMT_CODEX_EXECUTABLE".into(), bin.to_string_lossy().into_owned());
    small_env.insert(
        "CODEX_CONFIG".into(),
        serde_json::json!({
            "model": "deepseek-v4.1-flash",
            "model_context_window": 200000,
            "model_auto_compact_token_limit": 200000
        })
        .to_string(),
    );
    prepare_codex_model_catalog_for_proxy(&mut small_env);
    assert!(!small_env.contains_key("OMT_CODEX_MODEL_CATALOG"));
}

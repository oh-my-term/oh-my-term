//! Pi ACP overlay and path/trust configuration.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Map, Value};

use super::child_env;
use crate::llm_proxy::provider::{LlmProtocol, LlmProviderConfig};

pub(super) const PI_SESSION_DIR_KEYS: [&str; 2] =
    ["PI_ACP_SESSION_DIR", "PI_CODING_AGENT_SESSION_DIR"];

pub(super) fn pi_proxy_flag(arg: &str) -> Option<(&'static str, Option<&str>)> {
    let (flag, value) = arg
        .split_once('=')
        .map_or((arg, None), |(flag, value)| (flag, Some(value)));
    let key = match flag {
        "--agent-dir" => "PI_CODING_AGENT_DIR",
        "--session-dir" => "PI_ACP_SESSION_DIR",
        "--model" => "PI_ACP_MODEL",
        _ => return None,
    };
    Some((key, value))
}

pub(crate) fn configure_pi_proxy_args(
    command: &mut Command,
    args: &[String],
) -> Result<(), String> {
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if let Some((key, value)) = pi_proxy_flag(arg) {
            let value = value
                .or_else(|| {
                    args.next()
                        .map(String::as_str)
                        .filter(|value| !value.starts_with("--"))
                })
                .ok_or_else(|| format!("{arg} requires a value"))?;
            if key != "PI_ACP_MODEL" {
                command.env(key, value);
            }
        } else {
            command.arg(arg);
        }
    }
    Ok(())
}

fn pi_home(command: &Command) -> Result<PathBuf, String> {
    #[cfg(windows)]
    let home_keys = ["USERPROFILE", "HOME"];
    #[cfg(not(windows))]
    let home_keys = ["HOME", "USERPROFILE"];
    home_keys
        .into_iter()
        .find_map(|key| child_env(command, key).filter(|path| !path.is_empty()))
        .map(PathBuf::from)
        .ok_or_else(|| "Pi config needs a home directory".into())
}

fn expand_pi_launch_path(
    command: &Command,
    cwd: &Path,
    key: &str,
    path: &Path,
) -> Result<PathBuf, String> {
    let expanded;
    let path = if let Ok(tail) = path.strip_prefix("~") {
        expanded = pi_home(command)?.join(tail);
        &expanded
    } else {
        path
    };
    resolve_pi_path(cwd, path).map_err(|e| format!("resolve {key}: {e}"))
}

fn pi_agent_paths(command: &Command, cwd: &Path) -> Result<(PathBuf, Option<PathBuf>), String> {
    let agent_dir = match child_env(command, "PI_CODING_AGENT_DIR") {
        Some(dir) => expand_pi_launch_path(command, cwd, "PI_CODING_AGENT_DIR", Path::new(&dir))?,
        None => expand_pi_launch_path(
            command,
            cwd,
            "Pi home",
            &pi_home(command)?.join(".pi").join("agent"),
        )?,
    };
    let sessions_dir = PI_SESSION_DIR_KEYS
        .into_iter()
        .find_map(|key| {
            // The ACP adapter resolves an explicit empty path to cwd. The Pi
            // CLI alias is effective only when nonempty.
            child_env(command, key)
                .filter(|dir| key == "PI_ACP_SESSION_DIR" || !dir.is_empty())
                .map(|dir| expand_pi_launch_path(command, cwd, key, Path::new(&dir)))
        })
        .transpose()?;
    Ok((agent_dir, sessions_dir))
}

fn resolve_pi_path(cwd: &Path, path: &Path) -> std::io::Result<PathBuf> {
    #[cfg(windows)]
    let resolved = {
        use std::path::{Component, Prefix};
        let mut parts = path.components();
        match parts.next() {
            Some(Component::Prefix(prefix)) if !path.has_root() => {
                let Prefix::Disk(drive) = prefix.kind() else {
                    return Err(std::io::Error::from(std::io::ErrorKind::InvalidInput));
                };
                let same_drive = matches!(
                    cwd.components().next(),
                    Some(Component::Prefix(prefix))
                        if matches!(prefix.kind(), Prefix::Disk(current) | Prefix::VerbatimDisk(current) if current.eq_ignore_ascii_case(&drive))
                );
                if same_drive {
                    cwd.join(parts.as_path())
                } else {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "drive-relative path requires the ACP working directory's drive",
                    ));
                }
            }
            _ => cwd.join(path),
        }
    };
    #[cfg(not(windows))]
    let resolved = cwd.join(path);
    std::path::absolute(resolved)
}

#[cfg(any(windows, test))]
fn pi_windows_native_path(path: &str) -> std::borrow::Cow<'_, str> {
    if path
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(r"\\?\UNC\"))
    {
        return format!(r"\\{}", &path[8..]).into();
    }
    path.strip_prefix(r"\\?\")
        .filter(|native| native.as_bytes().get(1) == Some(&b':'))
        .unwrap_or(path)
        .into()
}

#[cfg(any(windows, test))]
fn pi_windows_workspace_name(cwd: &str) -> String {
    let native = cwd.replace('/', r"\");
    // Rust canonicalize uses extended-length paths. Pi's native session
    // directory is normally named from its DOS/UNC working-directory spelling.
    let native = pi_windows_native_path(&native);
    let normalized = native.strip_prefix('\\').unwrap_or(&native);
    format!("--{}--", normalized.replace(['\\', ':'], "-"))
}

fn pi_default_sessions_dir(source_dir: &Path, cwd: &Path) -> Result<PathBuf, String> {
    let cwd = cwd
        .to_str()
        .ok_or("Pi working directory is not valid UTF-8")?;
    #[cfg(windows)]
    let name = pi_windows_workspace_name(cwd);
    #[cfg(not(windows))]
    let name = format!(
        "--{}--",
        cwd.strip_prefix(['/', '\\'])
            .unwrap_or(cwd)
            .replace(['/', '\\', ':'], "-")
    );
    Ok(source_dir.join("sessions").join(name))
}

fn read_pi_settings(path: &Path) -> Result<Map<String, Value>, String> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => {
            let raw = std::fs::read_to_string(path)
                .map_err(|e| format!("read Pi settings.json ({}): {e}", path.display()))?;
            if raw.is_empty() {
                return Ok(Map::new());
            }
            serde_json::from_str(raw.strip_prefix('\u{feff}').unwrap_or(&raw)).map_err(|e| {
                format!(
                    "parse Pi settings.json ({}) at line {}, column {}: {:?}",
                    path.display(),
                    e.line(),
                    e.column(),
                    e.classify()
                )
            })
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Map::new()),
        Err(e) => Err(format!(
            "inspect Pi settings.json ({}): {e}",
            path.display()
        )),
    }
}

fn normalize_lexical_path(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut normalized = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(
                    normalized.components().next_back(),
                    Some(Component::Normal(_))
                ) {
                    normalized.pop();
                } else if !normalized.has_root() {
                    normalized.push(part);
                }
            }
            _ => normalized.push(part),
        }
    }
    normalized
}

fn pi_trust_path(cwd: &Path, path: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    let cwd_windows = cwd.to_str()?.replace('/', r"\");
    #[cfg(windows)]
    let native_cwd = pi_windows_native_path(&cwd_windows);
    #[cfg(windows)]
    let cwd = Path::new(native_cwd.as_ref());
    #[cfg(windows)]
    let path_windows = path.to_str()?.replace('/', r"\");
    #[cfg(windows)]
    let native_path = pi_windows_native_path(&path_windows);
    #[cfg(windows)]
    let path = Path::new(native_path.as_ref());
    let absolute = resolve_pi_path(cwd, path).ok()?;
    let normalized = normalize_lexical_path(&absolute);
    #[cfg(windows)]
    return Some(PathBuf::from(
        normalized.to_str()?.replace('/', "\\").to_lowercase(),
    ));
    #[cfg(not(windows))]
    Some(normalized)
}

type PiTrustRecord = (String, Map<String, Value>);

fn read_pi_trust(path: &Path) -> Result<Option<PiTrustRecord>, String> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("inspect Pi trust.json: {error}")),
    }
    if !std::fs::metadata(path)
        .map_err(|error| format!("inspect Pi trust.json: {error}"))?
        .is_file()
    {
        return Err("Pi trust.json must be a regular file".into());
    }
    let raw =
        std::fs::read_to_string(path).map_err(|error| format!("read Pi trust.json: {error}"))?;
    let decisions: Map<String, Value> =
        serde_json::from_str(raw.strip_prefix('\u{feff}').unwrap_or(&raw)).map_err(|error| {
            format!(
                "parse Pi trust.json at line {}, column {}",
                error.line(),
                error.column()
            )
        })?;
    if decisions
        .values()
        .any(|decision| !decision.is_boolean() && !decision.is_null())
    {
        return Err("Pi trust.json decisions must be true, false, or null".into());
    }
    Ok(Some((raw, decisions)))
}

#[cfg(windows)]
fn pi_windows_trust_aliases(cwd: &Path, decisions: &Map<String, Value>) -> Map<String, Value> {
    let mut by_path = HashMap::<String, [Option<bool>; 2]>::new();
    for (path, decision) in decisions {
        let Some(decision) = decision.as_bool() else {
            continue;
        };
        let Some(key) = pi_trust_path(cwd, Path::new(path)) else {
            continue;
        };
        let Ok(key) = key.into_os_string().into_string() else {
            continue;
        };
        let verbatim = usize::from(path.replace('/', r"\").starts_with(r"\\?\"));
        by_path.entry(key).or_default()[verbatim].get_or_insert(decision);
    }
    let mut aliases = Map::new();
    for (path, decisions) in by_path {
        // Pi keeps the first decision within each path spelling. If an old
        // entry used the other Windows namespace, either denial still applies.
        let decision = decisions.into_iter().flatten().all(|allow| allow);
        if let Some(unc) = path
            .strip_prefix(r"\\")
            .filter(|rest| !rest.starts_with(['?', '.']))
        {
            aliases.insert(format!(r"\\?\UNC\{unc}"), Value::Bool(decision));
        } else if path.as_bytes().get(1) == Some(&b':') {
            aliases.insert(format!(r"\\?\{path}"), Value::Bool(decision));
        }
        aliases.insert(path, Value::Bool(decision));
    }
    aliases
}

fn pi_saved_project_trust(cwd: &Path, decisions: &Map<String, Value>) -> Option<bool> {
    let cwd_key = pi_trust_path(cwd, cwd)?;
    let decisions: Vec<_> = decisions
        .iter()
        .filter_map(|(path, decision)| {
            Some((pi_trust_path(cwd, Path::new(path))?, decision.as_bool()?))
        })
        .collect();
    for parent in cwd_key.ancestors() {
        if let Some((_, decision)) = decisions.iter().find(|(path, _)| path == parent) {
            return Some(*decision);
        }
    }
    None
}

fn pi_trust_all_projects(
    command: &Command,
    provider: &LlmProviderConfig,
    proxy_env: &HashMap<String, String>,
) -> bool {
    // The adapter treats --trust-projects as a switch even with an inline value.
    let has_flag = command
        .get_args()
        .filter_map(OsStr::to_str)
        .chain(provider.extra_args.iter().map(String::as_str))
        .any(|arg| arg.split('=').next() == Some("--trust-projects"));
    let env = proxy_env
        .iter()
        .filter(|(key, _)| {
            key.as_str() == "PI_ACP_TRUST_PROJECTS"
                || (cfg!(windows) && key.eq_ignore_ascii_case("PI_ACP_TRUST_PROJECTS"))
        })
        .last()
        .map(|(_, value)| OsString::from(value))
        .or_else(|| child_env(command, "PI_ACP_TRUST_PROJECTS"));
    has_flag
        || env.is_some_and(|value| {
            let value = value.to_string_lossy();
            !value.is_empty()
                && !matches!(value.to_ascii_lowercase().as_str(), "0" | "false" | "off")
        })
}

#[cfg(windows)]
fn pi_windows_settings_path(path: &str) -> PathBuf {
    // Pi accepts Git Bash, Cygwin and WSL drive spellings in settings.
    if let Some(rest) = path.strip_prefix('/').filter(|rest| !rest.contains('\\')) {
        let rest = match rest.split_once('/') {
            Some((prefix, tail))
                if prefix.eq_ignore_ascii_case("mnt")
                    || prefix.eq_ignore_ascii_case("cygdrive") =>
            {
                tail
            }
            _ => rest,
        };
        let (drive, tail) = rest.split_once('/').unwrap_or((rest, ""));
        if drive.len() == 1 && drive.as_bytes()[0].is_ascii_alphabetic() {
            return PathBuf::from(format!(
                "{}:\\{}",
                drive.to_ascii_uppercase(),
                tail.replace('/', "\\")
            ));
        }
    }
    path.into()
}

fn pi_session_file_url(input: &str) -> Option<PathBuf> {
    let url = reqwest::Url::parse(input).ok()?;
    let path = url.path();
    // Pi uses Node's fileURLToPath, which rejects escaped separators and malformed escapes.
    if path.split('%').skip(1).any(|escaped| {
        escaped.get(..2).is_none_or(|hex| {
            !hex.bytes().all(|byte| byte.is_ascii_hexdigit())
                || hex.eq_ignore_ascii_case("2f")
                || (cfg!(windows) && hex.eq_ignore_ascii_case("5c"))
        })
    }) {
        return None;
    }
    #[cfg(windows)]
    {
        if url.host().is_some() {
            let share = path.strip_prefix('/')?.split('/').next()?;
            if share.is_empty() {
                return None;
            }
        } else if let Some(drive) = path.strip_prefix('/')
            && let Some(letter) = drive
                .as_bytes()
                .first()
                .filter(|byte| byte.is_ascii_alphabetic())
            && (&drive[1..] == ":" || drive[1..].eq_ignore_ascii_case("%3a"))
        {
            return Some(PathBuf::from(format!("{}:", char::from(*letter))));
        }
    }
    let path = url.to_file_path().ok()?;
    path.to_str().filter(|path| !path.contains('\0'))?;
    Some(path)
}

fn pi_settings_session_dir(
    command: &Command,
    source_dir: &Path,
    cwd: &Path,
    settings: &Map<String, Value>,
    project_trusted: bool,
) -> Result<PathBuf, String> {
    let project_path = cwd.join(".pi").join("settings.json");
    let project = if project_path.exists() && project_trusted {
        // The SDK reports project settings errors and loads the rest of the
        // session. Resolve storage from the global settings in that case.
        read_pi_settings(&project_path).unwrap_or_else(|error| {
            tracing::warn!(%error, "Pi will use global settings for the session directory");
            Map::new()
        })
    } else {
        Map::new()
    };
    let configured_dir = match project
        .get("sessionDir")
        .or_else(|| settings.get("sessionDir"))
    {
        Some(Value::String(path)) if !path.is_empty() => (|| {
            let path = if path.starts_with("file://") {
                pi_session_file_url(path).ok_or("Pi sessionDir is not a valid file URL")?
            } else {
                #[cfg(windows)]
                let path = pi_windows_settings_path(path);
                #[cfg(not(windows))]
                let path = PathBuf::from(path);
                path
            };
            expand_pi_launch_path(command, cwd, "Pi sessionDir", &path)
        })(),
        Some(Value::Null | Value::String(_) | Value::Bool(false)) | None => {
            return pi_default_sessions_dir(source_dir, cwd);
        }
        Some(Value::Number(number)) if number.as_f64() == Some(0.0) => {
            return pi_default_sessions_dir(source_dir, cwd);
        }
        Some(_) => Err("Pi sessionDir must be a path".into()),
    };
    match configured_dir {
        Ok(path) => Ok(path),
        Err(error) => {
            tracing::warn!(%error, "Pi will use its default session directory");
            pi_default_sessions_dir(source_dir, cwd)
        }
    }
}

pub(super) fn pi_config_path(path: &Path) -> Result<String, String> {
    let path = path.to_str().ok_or("Pi resource path is not valid UTF-8")?;
    // Pi classifies Windows verbatim path prefixes as glob patterns.
    #[cfg(windows)]
    let path = pi_windows_native_path(path);
    Ok(path.into())
}

fn rebase_pi_path(path: &str, source_dir: &Path) -> Result<Option<String>, String> {
    if path.is_empty()
        || path == "~"
        || path.starts_with("~/")
        || (cfg!(windows) && path.starts_with(r"~\"))
        || [
            "npm:", "git:", "github:", "http:", "https:", "ssh:", "builtin:", "file:",
        ]
        .into_iter()
        .any(|prefix| path.starts_with(prefix))
    {
        return Ok(None);
    }
    #[cfg(windows)]
    let native = pi_windows_native_path(path);
    #[cfg(not(windows))]
    let native = std::borrow::Cow::Borrowed(path);
    if Path::new(native.as_ref()).is_absolute() {
        return Ok((native.as_ref() != path).then(|| native.into_owned()));
    }
    let rebased = normalize_lexical_path(
        &resolve_pi_path(source_dir, Path::new(native.as_ref()))
            .map_err(|e| format!("resolve Pi resource path: {e}"))?,
    );
    pi_config_path(&rebased).map(Some)
}

#[cfg(unix)]
const PI_LINKED_DIRS: &[&str] = &[
    "skills",
    "npm",
    "git",
    "bin",
    "extensions",
    "themes",
    "prompts",
];

#[cfg(unix)]
fn uses_pi_resource_link(path: &Path) -> bool {
    let mut parts = path.components();
    let first = match parts.next() {
        Some(std::path::Component::CurDir) => parts.next(),
        first => first,
    };
    matches!(
        first,
        Some(std::path::Component::Normal(dir))
            if dir.to_str().is_some_and(|dir| PI_LINKED_DIRS.contains(&dir))
    ) && !parts.any(|part| part == std::path::Component::ParentDir)
}

fn reference_pi_resources(
    settings: &mut Map<String, Value>,
    source_dir: &Path,
) -> Result<(), String> {
    for key in ["skills", "extensions", "prompts", "themes"] {
        let mut paths = Vec::new();
        if let Some(entries) = settings.get(key).and_then(Value::as_array) {
            for entry in entries {
                let Some(value) = entry.as_str() else {
                    paths.push(entry.clone());
                    continue;
                };
                let prefix = &value[..usize::from(value.starts_with(['+', '-', '!']))];
                let input = &value[prefix.len()..];
                #[cfg(windows)]
                let is_glob = pi_windows_native_path(input).contains(['*', '?']);
                #[cfg(not(windows))]
                let is_glob = input.contains(['*', '?']);
                let is_pattern = !prefix.is_empty() || is_glob;
                let input = if is_pattern { input } else { input.trim() };
                #[cfg(unix)]
                {
                    if !is_pattern && uses_pi_resource_link(Path::new(input)) {
                        paths.push(entry.clone());
                        continue;
                    }
                    if is_pattern
                        && let Ok(relative) = Path::new(input).strip_prefix(source_dir)
                        && uses_pi_resource_link(relative)
                    {
                        paths.push(Value::String(format!(
                            "{prefix}{}",
                            pi_config_path(relative)?
                        )));
                    }
                }
                let Some(rebased) = rebase_pi_path(input, source_dir)? else {
                    paths.push(entry.clone());
                    continue;
                };
                // Keep patterns matching relative to the overlay's default links,
                // and patterns the SDK can match against the basename.
                if is_glob || prefix == "!" || (cfg!(unix) && is_pattern) {
                    paths.push(entry.clone());
                }
                paths.push(Value::String(format!("{prefix}{rebased}")));
            }
        }
        #[cfg(windows)]
        {
            let default_path = source_dir.join(key);
            if default_path.exists() {
                paths.push(Value::String(pi_config_path(&default_path)?));
            }
        }
        if !paths.is_empty() {
            settings.insert(key.into(), Value::Array(paths));
        }
    }
    if let Some(packages) = settings.get_mut("packages").and_then(Value::as_array_mut) {
        for package in packages {
            let path = if package.is_string() {
                &mut *package
            } else if let Some(source) = package.get_mut("source") {
                source
            } else {
                continue;
            };
            if let Some(input) = path.as_str()
                && let Some(rebased) = rebase_pi_path(input.trim(), source_dir)?
            {
                *path = Value::String(rebased);
            }
        }
    }
    Ok(())
}

#[cfg(all(test, unix))]
pub(in crate::llm_proxy) fn prepare_pi_agent_dir_overlay(
    proxy_base: &str,
    provider: &LlmProviderConfig,
    model: &str,
    ctx_window: u64,
    source_dir: &Path,
) -> Result<tempfile::TempDir, String> {
    let mut command = Command::new("pi");
    command
        .current_dir(source_dir)
        .env("PI_CODING_AGENT_DIR", source_dir)
        .env_remove("PI_ACP_SESSION_DIR")
        .env_remove("PI_CODING_AGENT_SESSION_DIR");
    prepare_pi_overlay(
        proxy_base,
        provider,
        model,
        ctx_window,
        &command,
        &HashMap::new(),
    )
    .map(|(overlay, _)| overlay)
}

pub(super) fn prepare_pi_overlay(
    proxy_base: &str,
    provider: &LlmProviderConfig,
    model: &str,
    ctx_window: u64,
    command: &Command,
    proxy_env: &HashMap<String, String>,
) -> Result<(tempfile::TempDir, PathBuf), String> {
    let cwd = command
        .get_current_dir()
        .ok_or("Pi config needs an ACP working directory")?;
    let (source_dir, explicit_sessions_dir) = pi_agent_paths(command, cwd)?;
    let source_dir = source_dir.as_path();
    let mut settings = read_pi_settings(&source_dir.join("settings.json"))?;
    let default_trust =
        settings.get("defaultProjectTrust").and_then(Value::as_str) == Some("always");
    let trust_path = source_dir.join("trust.json");
    let (trust, project_trusted) = match read_pi_trust(&trust_path) {
        Ok(Some((raw, decisions))) => {
            let trust_cwd = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
            #[cfg(windows)]
            let (raw, decisions) = {
                let _ = raw;
                let aliases = pi_windows_trust_aliases(&trust_cwd, &decisions);
                (
                    serde_json::to_string(&aliases)
                        .map_err(|e| format!("serialize Pi trust.json: {e}"))?,
                    aliases,
                )
            };
            let trusted = pi_saved_project_trust(&trust_cwd, &decisions).unwrap_or(default_trust);
            (Some(raw), trusted)
        }
        Ok(None) => (None, default_trust),
        Err(error) => {
            tracing::warn!(path = %trust_path.display(), %error, "Could not read Pi project trust decisions");
            settings.insert("defaultProjectTrust".into(), Value::from("never"));
            (None, false)
        }
    };
    // openma-pi-acp creates the session from its launch options but may look up
    // the settings file again on load. Give both operations the resolved path.
    let sessions_dir = match explicit_sessions_dir {
        Some(dir) => dir,
        None => pi_settings_session_dir(
            command,
            source_dir,
            cwd,
            &settings,
            project_trusted || pi_trust_all_projects(command, provider, proxy_env),
        )?,
    };
    let mut builder = tempfile::Builder::new();
    builder.prefix("omt-pi-agent-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let temp = builder
        .tempdir()
        .map_err(|e| format!("create Pi overlay: {e}"))?;
    #[cfg(unix)]
    for entry in PI_LINKED_DIRS {
        let src = source_dir.join(entry);
        match std::fs::symlink_metadata(&src) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("inspect Pi resource {entry}: {e}")),
            Ok(_) => {}
        }
        std::fs::metadata(&src).map_err(|e| format!("read Pi resource {entry}: {e}"))?;
        let dst = temp.path().join(entry);
        let linked = std::os::unix::fs::symlink(&src, &dst);
        linked.map_err(|e| format!("link Pi resource {entry}: {e}"))?;
    }

    if let Some(trust) = trust {
        std::fs::write(temp.path().join("trust.json"), trust)
            .map_err(|e| format!("write Pi trust.json: {e}"))?;
    }
    // Pi loads one context file in this order, and each system prompt separately.
    // Select in the source directory so differently cased names never collide
    // when the temporary directory is on a case-insensitive volume.
    for candidates in [
        &[
            "AGENTS.override.md",
            "AGENTS.md",
            "AGENTS.MD",
            "CLAUDE.md",
            "CLAUDE.MD",
        ][..],
        &["SYSTEM.md"],
        &["APPEND_SYSTEM.md"],
    ] {
        for name in candidates {
            let src = source_dir.join(name);
            match std::fs::metadata(&src) {
                Ok(meta) if meta.is_file() => {}
                Ok(_) => continue,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(format!("inspect Pi {name}: {e}")),
            }
            if candidates.len() > 1
                && let Err(error) = std::fs::File::open(&src)
            {
                tracing::warn!(file = *name, %error, "Could not read Pi context file");
                continue;
            }
            let dst = temp.path().join(name);
            #[cfg(unix)]
            std::os::unix::fs::symlink(&src, &dst).map_err(|e| format!("link Pi {name}: {e}"))?;
            #[cfg(windows)]
            {
                let bytes = std::fs::read(&src).map_err(|e| format!("read Pi {name}: {e}"))?;
                std::fs::write(&dst, bytes).map_err(|e| format!("copy Pi {name}: {e}"))?;
            }
            break;
        }
    }

    let default_max_tokens = (ctx_window / 2).clamp(1, 16_384);
    let (api_kind, base_url, api_key_env) = match provider.protocol {
        LlmProtocol::Anthropic => (
            "anthropic-messages",
            proxy_base.to_string(),
            "$ANTHROPIC_API_KEY",
        ),
        LlmProtocol::Openai => (
            "openai-completions",
            format!("{proxy_base}/v1"),
            "$OPENAI_API_KEY",
        ),
        LlmProtocol::OpenaiResponses => (
            "openai-responses",
            format!("{proxy_base}/v1"),
            "$OPENAI_API_KEY",
        ),
    };
    let mut pi_models: Vec<Value> = Vec::new();
    let mut enabled_models: Vec<String> = Vec::new();
    let mut seen_ids = std::collections::HashSet::new();
    for m in &provider.models {
        let (clean_id, _) = super::strip_claude_model_context_suffix(&m.id);
        if clean_id.is_empty() || !seen_ids.insert(clean_id.clone()) {
            continue;
        }
        let m_ctx = super::provider_context_window(provider, Some(m), None).unwrap_or(ctx_window);
        let m_out = m
            .max_output_tokens
            .unwrap_or_else(|| (m_ctx / 2).clamp(1, 16_384));
        let label = if m.display_name.trim().is_empty() {
            format!("{clean_id} ({})", provider.name)
        } else {
            format!("{} ({})", m.display_name.trim(), provider.name)
        };
        let input_caps: Vec<&str> = if m.supports_vision {
            vec!["text", "image"]
        } else {
            vec!["text"]
        };
        pi_models.push(serde_json::json!({
            "id": clean_id,
            "name": label,
            "reasoning": !m.thinking_levels.is_empty(),
            "input": input_caps,
            "contextWindow": m_ctx,
            "maxTokens": m_out,
        }));
        enabled_models.push(format!("omt-proxy/{clean_id}"));
    }
    if !seen_ids.contains(model) {
        pi_models.insert(
            0,
            serde_json::json!({
                "id": model,
                "name": format!("{model} ({})", provider.name),
                "input": ["text", "image"],
                "contextWindow": ctx_window,
                "maxTokens": default_max_tokens,
            }),
        );
        enabled_models.insert(0, format!("omt-proxy/{model}"));
    }
    // The overlay owns the provider list. Pi's original models/auth files may contain credentials.
    let models = serde_json::json!({ "providers": { "omt-proxy": {
        "baseUrl": base_url,
        "api": api_kind,
        "apiKey": api_key_env,
        "authHeader": true,
        "models": pi_models,
    } } });

    settings.retain(|key, _| {
        matches!(
            key.as_str(),
            "packages"
                | "skills"
                | "extensions"
                | "prompts"
                | "themes"
                | "enableSkillCommands"
                | "defaultProjectTrust"
        )
    });
    reference_pi_resources(&mut settings, source_dir)?;
    settings.insert(
        "sessionDir".into(),
        Value::String(pi_config_path(&sessions_dir)?),
    );
    settings.insert("defaultProvider".into(), serde_json::json!("omt-proxy"));
    settings.insert("defaultModel".into(), serde_json::json!(model));
    settings.insert("enabledModels".into(), serde_json::json!(enabled_models));

    for (name, config) in [
        ("models.json", models),
        ("settings.json", serde_json::Value::Object(settings)),
    ] {
        let bytes =
            serde_json::to_vec_pretty(&config).map_err(|e| format!("serialize Pi {name}: {e}"))?;
        std::fs::write(temp.path().join(name), bytes)
            .map_err(|e| format!("write Pi {name}: {e}"))?;
    }
    Ok((temp, sessions_dir))
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm_proxy::agent_config::{AgentLaunchConfig, prepare_agent_launch};
    use crate::llm_proxy::provider::LlmProviderConfig;
    use std::fs;

    #[test]
    fn pi_windows_workspace_names_match_native_layout() {
        for (cwd, directory) in [
            (r"C:/工作区/子目录", "--C--工作区-子目录--"),
            (r"C:\", "--C----"),
            (r"\\?\C:\工作区", "--C--工作区--"),
            (r"\\server\share\工作区", "---server-share-工作区--"),
            (r"//server/share/工作区", "---server-share-工作区--"),
            (r"\\?\UNC\server\share\工作区", "---server-share-工作区--"),
        ] {
            assert_eq!(pi_windows_workspace_name(cwd), directory);
        }
    }

    #[test]
    fn pi_command_paths_honor_environment_precedence_and_explicit_empty_values() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().canonicalize().unwrap();
        let config = cwd.join("custom-config");
        fs::create_dir_all(config.join("skills")).unwrap();
        fs::write(config.join("skills").join("review.md"), "Review skill").unwrap();
        fs::write(config.join("auth.json"), "fixture credential").unwrap();

        let mut command = Command::new("openma-pi-acp");
        command
            .current_dir(&cwd)
            .env("PI_CODING_AGENT_DIR", "custom-config")
            .env("PI_ACP_SESSION_DIR", "descriptor-sessions")
            .env("PI_CODING_AGENT_SESSION_DIR", "cli-sessions");
        assert_eq!(
            pi_agent_paths(&command, &cwd).unwrap(),
            (config.clone(), Some(cwd.join("descriptor-sessions")))
        );
        let session_key = if cfg!(windows) {
            "pi_acp_session_dir"
        } else {
            "PI_ACP_SESSION_DIR"
        };
        command.env(session_key, "session-override");
        let mut provider: LlmProviderConfig = serde_json::from_value(serde_json::json!({
            "id": "acceptance",
            "name": "Acceptance",
            "base_url": "http://127.0.0.1:1",
            "api_key": "fixture-only",
            "default_model": "acceptance-model",
        }))
        .unwrap();
        let AgentLaunchConfig {
            env,
            temp_agent_dir,
            ..
        } = prepare_agent_launch(
            "pi",
            "http://127.0.0.1:2",
            "fixture-token",
            &provider,
            None,
            &command,
        )
        .unwrap();
        let overlay = temp_agent_dir.unwrap();
        assert!(!overlay.path().join("auth.json").exists());
        assert!(!overlay.path().join("sessions").exists());
        let sessions = cwd.join("session-override");
        for key in PI_SESSION_DIR_KEYS {
            assert_eq!(env[key], pi_config_path(&sessions).unwrap());
        }
        assert!(!cwd.join("descriptor-sessions").exists());
        assert!(!cwd.join("cli-sessions").exists());

        command
            .env("PI_CODING_AGENT_DIR", "")
            .env("PI_ACP_SESSION_DIR", "");
        assert_eq!(
            pi_agent_paths(&command, &cwd).unwrap(),
            (cwd.clone(), Some(cwd.clone()))
        );
        command.env_remove("PI_ACP_SESSION_DIR");
        assert_eq!(
            pi_agent_paths(&command, &cwd).unwrap(),
            (cwd.clone(), Some(cwd.join("cli-sessions")))
        );
        command.env("PI_CODING_AGENT_SESSION_DIR", "");
        assert_eq!(pi_agent_paths(&command, &cwd).unwrap(), (cwd.clone(), None));

        configure_pi_proxy_args(
            &mut command,
            &[
                "--model=old-provider/first",
                "--agent-dir=custom-config",
                "--quiet-startup",
                "--model",
                "old-provider/second",
                "--session-dir",
                "args-sessions",
            ]
            .map(String::from),
        )
        .unwrap();
        assert_eq!(
            pi_agent_paths(&command, &cwd).unwrap(),
            (config, Some(cwd.join("args-sessions")))
        );
        assert!(command.get_args().eq([OsStr::new("--quiet-startup")]));
        assert!(
            configure_pi_proxy_args(
                &mut command,
                &["--agent-dir", "--quiet-startup"].map(String::from)
            )
            .is_err()
        );

        let launch = prepare_agent_launch(
            "pi",
            "http://127.0.0.1:2",
            "fixture-token",
            &provider,
            Some("omt-proxy/confirmed-model"),
            &command,
        )
        .unwrap();
        assert_eq!(launch.env["PI_ACP_MODEL"], "omt-proxy/confirmed-model");

        for args in [
            vec!["--agent-dir=unisolated"],
            vec!["--model=old-provider/model"],
            vec!["--model", "old-provider/model"],
            vec!["--session-dir", "extra-sessions"],
        ] {
            provider.extra_args = args.into_iter().map(String::from).collect();
            let error = prepare_agent_launch(
                "pi",
                "http://127.0.0.1:2",
                "fixture-token",
                &provider,
                None,
                &command,
            )
            .err();
            assert_eq!(
                error.as_deref(),
                Some(
                    "Pi provider extra_args cannot override --agent-dir, --session-dir, or --model"
                )
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn pi_windows_paths_resolve_relative_to_the_child_drive() {
        let cwd = Path::new(r"C:\workspace");
        assert_eq!(
            resolve_pi_path(cwd, Path::new(r"C:profiles\pi")).unwrap(),
            Path::new(r"C:\workspace\profiles\pi")
        );
        assert_eq!(
            resolve_pi_path(cwd, Path::new(r"\profiles\pi")).unwrap(),
            Path::new(r"C:\profiles\pi")
        );
        assert!(resolve_pi_path(cwd, Path::new(r"D:profiles\pi")).is_err());
        assert_eq!(
            pi_windows_settings_path("/mnt/d/pi/sessions"),
            Path::new(r"D:\pi\sessions")
        );
        assert_eq!(
            pi_windows_settings_path("/cygdrive/e/pi"),
            Path::new(r"E:\pi")
        );
        assert_eq!(pi_windows_settings_path("/foo/pi"), Path::new("/foo/pi"));
    }

    #[test]
    fn pi_overlay_rebases_custom_resources_and_preserves_source_files() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().canonicalize().unwrap();
        let files = [
            ("team/skills/extra/SKILL.md", "skill"),
            ("team/extensions/extra.ts", "extension"),
            ("team/prompts/extra.md", "prompt"),
            ("team/themes/extra.json", "theme"),
            (
                "team/local-package/skills/package-skill/SKILL.md",
                "package",
            ),
        ];
        for (file, contents) in files {
            let file = source.join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, contents).unwrap();
        }
        fs::create_dir(source.join("skills")).unwrap();
        let native_settings = serde_json::json!({
            "skills": ["team/skills", "./skills", "!extra"],
            "extensions": ["./team/extensions", "-team/extensions/disabled.ts", "-builtin:mcp"],
            "prompts": ["team/prompts"],
            "themes": ["team/themes"],
            "packages": [
                {"source":"team/local-package", "skills": ["+skills/package-skill"]},
                "npm:pi-package", "git:https://example.invalid/pi/package", "~/pi-local",
            ],
        });
        fs::write(source.join("settings.json"), native_settings.to_string()).unwrap();
        let provider = serde_json::from_value(serde_json::json!({
            "id": "acceptance",
            "name": "Acceptance",
            "base_url": "http://127.0.0.1:1",
            "api_key": "fixture-only",
        }))
        .unwrap();

        let mut command = Command::new("pi");
        command
            .current_dir(&source)
            .env("PI_CODING_AGENT_DIR", &source)
            .env("PI_ACP_SESSION_DIR", source.join("sessions"));
        let (overlay, _) = prepare_pi_overlay(
            "http://127.0.0.1:2",
            &provider,
            "acceptance-model",
            200_000,
            &command,
            &HashMap::new(),
        )
        .unwrap();
        let settings: Value =
            serde_json::from_slice(&fs::read(overlay.path().join("settings.json")).unwrap())
                .unwrap();
        for (index, key) in ["skills", "extensions", "prompts", "themes"]
            .into_iter()
            .enumerate()
        {
            let path = Path::new(settings[key][0].as_str().unwrap());
            assert_eq!(
                path,
                Path::new(&pi_config_path(&source.join("team").join(key)).unwrap())
            );
            let (file, contents) = files[index];
            let relative = Path::new(file)
                .strip_prefix(Path::new("team").join(key))
                .unwrap();
            assert_eq!(fs::read_to_string(path.join(relative)).unwrap(), contents);
        }
        assert!(
            settings["skills"]
                .as_array()
                .unwrap()
                .contains(&Value::from("!extra"))
        );
        assert!(
            settings["extensions"]
                .as_array()
                .unwrap()
                .contains(&Value::from("-builtin:mcp"))
        );
        assert_eq!(
            settings["packages"][0]["skills"],
            native_settings["packages"][0]["skills"]
        );
        let package = Path::new(settings["packages"][0]["source"].as_str().unwrap());
        assert_eq!(
            fs::read_to_string(package.join("skills/package-skill/SKILL.md")).unwrap(),
            "package"
        );
        assert_eq!(
            settings["packages"].as_array().unwrap()[1..],
            native_settings["packages"].as_array().unwrap()[1..]
        );
        #[cfg(unix)]
        assert_eq!(settings["skills"][1], "./skills");

        overlay.close().unwrap();
        assert_eq!(
            fs::read_to_string(source.join("settings.json")).unwrap(),
            native_settings.to_string()
        );
    }

    #[test]
    fn pi_settings_session_dir_obeys_project_trust_and_explicit_overrides() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let cwd = root.join("project");
        let source = root.join("pi-config");
        fs::create_dir_all(cwd.join(".pi")).unwrap();
        fs::create_dir(&source).unwrap();
        let user_settings =
            r#"{ "defaultProjectTrust": "never", "sessionDir": "~/user-sessions" }"#;
        fs::write(
            source.join("settings.json"),
            format!("\u{feff}{user_settings}"),
        )
        .unwrap();
        fs::write(
            cwd.join(".pi").join("settings.json"),
            r#"{ "sessionDir": "project-sessions" }"#,
        )
        .unwrap();
        fs::write(source.join("AGENTS.md"), "User instructions").unwrap();
        let mut command = Command::new("pi");
        command
            .current_dir(&cwd)
            .env("HOME", &root)
            .env("USERPROFILE", &root)
            .env("PI_CODING_AGENT_DIR", &source)
            .env_remove("PI_ACP_SESSION_DIR")
            .env_remove("PI_CODING_AGENT_SESSION_DIR")
            .env_remove("PI_ACP_TRUST_PROJECTS");
        let provider = serde_json::from_value(serde_json::json!({
            "id": "acceptance",
            "name": "Acceptance",
            "base_url": "http://127.0.0.1:1",
            "api_key": "fixture-only",
            "default_model": "acceptance-model",
        }))
        .unwrap();
        let launch = |command: &Command| {
            prepare_agent_launch(
                "pi",
                "http://127.0.0.1:2",
                "fixture-token",
                &provider,
                None,
                command,
            )
            .unwrap()
        };
        let trust_path = source.join("trust.json");
        let denied =
            serde_json::json!({ root.to_str().unwrap(): true, cwd.to_str().unwrap(): false });
        fs::write(&trust_path, denied.to_string()).unwrap();
        let denied_launch = launch(&command);
        assert_eq!(
            denied_launch.env["PI_ACP_SESSION_DIR"],
            pi_config_path(&root.join("user-sessions")).unwrap()
        );
        let dir = denied_launch.temp_agent_dir.unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join("AGENTS.md")).unwrap(),
            "User instructions"
        );
        let assert_denial = || {
            let (raw, decisions) = read_pi_trust(&dir.path().join("trust.json"))
                .unwrap()
                .unwrap();
            assert_eq!(pi_saved_project_trust(&cwd, &decisions), Some(false));
            #[cfg(unix)]
            assert_eq!(raw, denied.to_string());
            #[cfg(windows)]
            let _ = raw;
        };
        assert_denial();
        let allowed = serde_json::json!({ root.to_str().unwrap(): true });
        fs::write(&trust_path, allowed.to_string()).unwrap();
        assert_eq!(
            launch(&command).env["PI_ACP_SESSION_DIR"],
            pi_config_path(&cwd.join("project-sessions")).unwrap()
        );
        assert_denial();
        for settings in ["", "  \n", "{broken"] {
            fs::write(cwd.join(".pi").join("settings.json"), settings).unwrap();
            assert_eq!(
                launch(&command).env["PI_ACP_SESSION_DIR"],
                pi_config_path(&root.join("user-sessions")).unwrap()
            );
        }
        for settings in [
            r#"{"sessionDir":null}"#,
            r#"{"sessionDir":""}"#,
            r#"{"sessionDir":7}"#,
            r#"{"sessionDir":"file://invalid:0/sessions"}"#,
            r#"{"sessionDir":"file:///C:/bad%2Fpath"}"#,
            r#"{"sessionDir":"file:///C:/bad%qqpath"}"#,
        ] {
            fs::write(cwd.join(".pi").join("settings.json"), settings).unwrap();
            assert_eq!(
                launch(&command).env["PI_ACP_SESSION_DIR"],
                pi_config_path(&pi_default_sessions_dir(&source, &cwd).unwrap()).unwrap()
            );
        }
        fs::remove_file(&trust_path).unwrap();
        fs::create_dir(&trust_path).unwrap();
        fs::write(
            source.join("settings.json"),
            user_settings.replace("never", "always"),
        )
        .unwrap();
        let withheld = launch(&command);
        assert_eq!(
            withheld.env["PI_ACP_SESSION_DIR"],
            pi_config_path(&root.join("user-sessions")).unwrap()
        );
        let overlay = withheld.temp_agent_dir.unwrap();
        assert!(!overlay.path().join("trust.json").exists());
        assert_eq!(
            read_pi_settings(&overlay.path().join("settings.json")).unwrap()["defaultProjectTrust"],
            "never"
        );
        fs::write(
            source.join("settings.json"),
            format!("\u{feff}{user_settings}"),
        )
        .unwrap();
        command.env("PI_CODING_AGENT_SESSION_DIR", "env-sessions");
        configure_pi_proxy_args(&mut command, &["--session-dir=explicit-sessions".into()]).unwrap();
        assert_eq!(
            launch(&command).env["PI_ACP_SESSION_DIR"],
            pi_config_path(&cwd.join("explicit-sessions")).unwrap()
        );
        assert_eq!(
            fs::read_to_string(source.join("settings.json")).unwrap(),
            format!("\u{feff}{user_settings}")
        );
    }

    #[test]
    fn pi_trust_store_uses_the_first_matching_decision_for_an_ancestor() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().join("project");
        fs::create_dir(&cwd).unwrap();
        let cwd = cwd.canonicalize().unwrap();
        let saved = |raw| pi_saved_project_trust(&cwd, &serde_json::from_str(raw).unwrap());
        assert_eq!(
            saved(r#"{ "missing/project": false, ".": null, "../project": true, "./": false }"#),
            Some(true)
        );
        assert_eq!(
            saved(r#"{ "missing/project": true, "./": false, "../project": true }"#),
            Some(false)
        );
        assert_eq!(saved(r#"{ "missing/project": true }"#), None);
    }

    #[cfg(windows)]
    #[test]
    fn pi_windows_trust_aliases_keep_the_nearest_decision_and_denials() {
        for (ordinary, extended) in [
            (r"C:\team", r"\\?\C:\team"),
            (r"\\server\share\team", r"\\?\UNC\server\share\team"),
        ] {
            let ordinary_child = format!(r"{ordinary}\project");
            let extended_child = format!(r"{extended}\project");
            let mut decisions = Map::new();
            decisions.insert(ordinary.into(), false.into());
            decisions.insert(extended_child.clone(), true.into());
            let cwd = Path::new(&extended_child);
            let aliases = pi_windows_trust_aliases(cwd, &decisions);
            assert_eq!(pi_saved_project_trust(cwd, &aliases), Some(true));
            assert_eq!(aliases[ordinary_child.to_lowercase().as_str()], true);
            decisions.insert(ordinary_child.clone(), false.into());
            let aliases = pi_windows_trust_aliases(cwd, &decisions);
            assert_eq!(pi_saved_project_trust(cwd, &aliases), Some(false));
            assert_eq!(aliases[ordinary_child.to_lowercase().as_str()], false);
            let extended_child = extended_child.to_lowercase().replace(r"\unc\", r"\UNC\");
            assert_eq!(aliases[extended_child.as_str()], false);
        }
    }

    #[test]
    fn pi_overlay_cleanup_preserves_persistent_session_and_resources() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("pi-agent");
        let workspace = root.path().join("工作区");
        fs::create_dir(&workspace).unwrap();
        let cwd = fs::canonicalize(&workspace).unwrap();
        let skill = Path::new("skills").join("review").join("SKILL.md");
        fs::create_dir_all(source.join(skill.parent().unwrap())).unwrap();
        fs::write(source.join(&skill), "Review skill").unwrap();
        #[cfg(windows)]
        {
            for directory in ["extensions", "prompts", "themes"] {
                fs::create_dir(source.join(directory)).unwrap();
            }
            fs::write(
                source.join("settings.json"),
                serde_json::json!({
                    "extensions": ["-./extensions/disabled.ts", "-builtin:mcp"],
                    "packages": ["npm:pi-package", {"source": "./local-package"}],
                })
                .to_string(),
            )
            .unwrap();
        }
        let provider = serde_json::from_value(serde_json::json!({
            "id": "acceptance",
            "name": "Acceptance",
            "base_url": "http://127.0.0.1:1",
            "api_key": "fixture-only",
        }))
        .unwrap();

        let mut command = Command::new("pi");
        command
            .current_dir(&cwd)
            .env("PI_CODING_AGENT_DIR", &source)
            .env_remove("PI_CODING_AGENT_SESSION_DIR")
            .env_remove("PI_ACP_SESSION_DIR");
        let prepare = || {
            prepare_pi_overlay(
                "http://127.0.0.1:2",
                &provider,
                "acceptance-model",
                200_000,
                &command,
                &HashMap::new(),
            )
            .unwrap()
        };
        #[cfg(unix)]
        let workspace_directory = format!("--{}--", cwd.to_str().unwrap()[1..].replace('/', "-"));
        #[cfg(windows)]
        let workspace_directory = pi_windows_workspace_name(cwd.to_str().unwrap());
        let session = Path::new("sessions")
            .join(&workspace_directory)
            .join("conversation.jsonl");

        let (overlay, sessions_dir) = prepare();
        let overlay_path = overlay.path().to_path_buf();
        let settings: Value =
            serde_json::from_slice(&fs::read(overlay_path.join("settings.json")).unwrap()).unwrap();
        assert_eq!(
            settings["sessionDir"],
            pi_config_path(&sessions_dir).unwrap()
        );
        assert!(!overlay_path.join("sessions").exists());
        let session_path = sessions_dir.join("conversation.jsonl");
        assert_eq!(session_path, source.join(&session));
        fs::create_dir_all(session_path.parent().unwrap()).unwrap();
        let record = "{\"type\":\"session\",\"id\":\"fixture\"}\n";
        fs::write(&session_path, record).unwrap();
        #[cfg(unix)]
        let skill_path = overlay_path.join(&skill);
        #[cfg(windows)]
        let skill_path = {
            let settings: serde_json::Value =
                serde_json::from_slice(&fs::read(overlay_path.join("settings.json")).unwrap())
                    .unwrap();
            for key in ["skills", "extensions", "prompts", "themes"] {
                let expected = source.join(key);
                assert!(
                    settings[key]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|value| value.as_str().map(Path::new) == Some(expected.as_path()))
                );
                assert!(!overlay_path.join(key).exists());
            }
            let disabled = settings["extensions"][0]
                .as_str()
                .unwrap()
                .strip_prefix('-')
                .unwrap();
            assert_eq!(
                Path::new(disabled),
                source.join("extensions").join("disabled.ts")
            );
            assert_eq!(settings["extensions"][1], "-builtin:mcp");
            assert_eq!(settings["packages"][0], "npm:pi-package");
            assert_eq!(
                Path::new(settings["packages"][1]["source"].as_str().unwrap()),
                source.join("local-package")
            );
            Path::new(settings["skills"][0].as_str().unwrap())
                .join("review")
                .join("SKILL.md")
        };
        assert_eq!(fs::read_to_string(skill_path).unwrap(), "Review skill");

        overlay.close().unwrap();
        assert!(!overlay_path.exists());
        assert_eq!(fs::read_to_string(source.join(&session)).unwrap(), record);
        assert_eq!(
            fs::read_to_string(source.join(&skill)).unwrap(),
            "Review skill"
        );

        let (reopened, sessions_dir) = prepare();
        let resumed = sessions_dir.join("conversation.jsonl");
        assert_eq!(fs::read_to_string(&resumed).unwrap(), record);
        let next_record = "{\"type\":\"message\"}\n";
        use std::io::Write;
        fs::OpenOptions::new()
            .append(true)
            .open(resumed)
            .unwrap()
            .write_all(next_record.as_bytes())
            .unwrap();
        reopened.close().unwrap();
        assert_eq!(
            fs::read_to_string(source.join(&session)).unwrap(),
            format!("{record}{next_record}")
        );
        assert_eq!(
            fs::read_to_string(source.join(&skill)).unwrap(),
            "Review skill"
        );
    }

    #[test]
    fn pi_relative_parent_exclusions_collapse_dotdot_lexically() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("nested").join("profile");
        let shared = root.path().join("nested").join("shared");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&shared).unwrap();
        let mut settings: Map<String, Value> = serde_json::from_value(serde_json::json!({
            "extensions": ["../shared", "-../shared/block.js"]
        }))
        .unwrap();
        reference_pi_resources(&mut settings, &source).unwrap();
        let entries: Vec<&str> = settings["extensions"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let expected_shared = pi_config_path(&shared).unwrap();
        let expected_block = format!("-{}", pi_config_path(&shared.join("block.js")).unwrap());
        assert!(entries.contains(&expected_shared.as_str()), "entries={entries:?}");
        assert!(entries.contains(&expected_block.as_str()), "entries={entries:?}");
    }
}

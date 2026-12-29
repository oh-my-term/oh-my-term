use super::*;
use std::{
    collections::HashMap,
    process::Stdio,
    sync::{LazyLock, Mutex},
};
use tokio_util::sync::CancellationToken;

struct Job {
    id: String,
    state: String,
    cancel: CancellationToken,
    log: Vec<String>,
    failure: Option<String>,
}

impl Job {
    fn snapshot(&self) -> Value {
        json!({"id":self.id,"state":self.state,"log":self.log,"failure":self.failure})
    }
}

static JOBS: LazyLock<Mutex<HashMap<String, Job>>> = LazyLock::new(Default::default);

fn packages(agent: &str, adapter: bool) -> Result<&'static str> {
    Ok(match (agent, adapter) {
        ("claude", false) => "@anthropic-ai/claude-code @agentclientprotocol/claude-agent-acp",
        ("claude", true) => "@agentclientprotocol/claude-agent-acp",
        ("codex", false) => "@openai/codex @agentclientprotocol/codex-acp",
        ("codex", true) => "@agentclientprotocol/codex-acp",
        ("pi", false) => "@earendil-works/pi-coding-agent@1 @openma/pi-acp",
        ("pi", true) => "@openma/pi-acp",
        ("qoder", false) => "@qoder-ai/qodercli",
        ("opencode", false) if cfg!(windows) => "opencode-ai",
        ("antigravity" | "opencode", false) => "",
        _ => bail!("Unsupported built-in installer"),
    })
}

const DEFAULT_MIRROR_REGISTRY: &str = "https://registry.npmmirror.com";
const MAX_LOG_LINES: usize = 80;

fn validate_registry_url(raw: &str) -> Result<Option<String>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    ensure!(trimmed.len() <= 256, "Registry URL is too long");
    ensure!(
        trimmed.starts_with("https://") || trimmed.starts_with("http://"),
        "Registry URL must start with https:// or http://"
    );
    ensure!(
        !trimmed.contains('@') && !trimmed.contains('?') && !trimmed.contains('#'),
        "Registry URL must not contain credentials, query strings, or fragments"
    );
    ensure!(
        trimmed.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'~' | b':' | b'/' | b'%')
        }),
        "Registry URL contains invalid characters"
    );
    let after_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or("");
    let host_port = after_scheme.split('/').next().unwrap_or("");
    ensure!(
        !host_port.is_empty() && !host_port.starts_with('.') && !host_port.starts_with(':'),
        "Registry URL is missing a valid host"
    );
    let host = host_port.split(':').next().unwrap_or("");
    if host.eq_ignore_ascii_case("registry.npmjs.org") {
        return Ok(None);
    }
    Ok(Some(trimmed.trim_end_matches('/').to_string()))
}

fn resolve_registry(mirror: bool, registry: &str) -> Result<Option<String>> {
    if !registry.trim().is_empty() {
        return validate_registry_url(registry);
    }
    if mirror {
        return Ok(Some(DEFAULT_MIRROR_REGISTRY.to_string()));
    }
    Ok(None)
}

fn installer(agent: &str, adapter: bool, registry: Option<&str>) -> Result<Command> {
    let packages = packages(agent, adapter)?;
    let mut cmd = if packages.is_empty() {
        #[cfg(unix)]
        {
            let url = if agent == "antigravity" {
                "https://antigravity.google/cli/install.sh"
            } else {
                "https://opencode.ai/install"
            };
            let mut c = Command::new("bash");
            c.args([
                "-o",
                "pipefail",
                "-c",
                r#"curl -fsSL --retry 3 --connect-timeout 15 "$1" | bash"#,
                "omt",
                url,
            ]);
            c
        }
        #[cfg(windows)]
        {
            let mut c = Command::new("powershell.exe");
            c.args(["-NoProfile","-NonInteractive","-Command","$ErrorActionPreference='Stop'; irm https://antigravity.google/cli/install.ps1 | iex"]);
            c
        }
    } else {
        #[cfg(unix)]
        let mut c = {
            let mut c = Command::new("sh");
            c.args(["-ec", include_str!("npm.sh"), "omt", "npm"]);
            c
        };
        #[cfg(windows)]
        let mut c =
            Command::new(crate::acp_registry::find_executable("npm").context("npm not found")?);
        c.args([
            "install",
            "-g",
            "--no-audit",
            "--no-fund",
            "--fetch-retries=5",
            "--loglevel=info",
        ]);
        if let Some(reg) = registry {
            c.arg(format!("--registry={reg}"));
            if reg.contains("npmmirror.com") {
                c.env("OMT_INSTALL_MIRROR", "1");
            }
        }
        c.args(packages.split_whitespace());
        c
    };
    #[cfg(unix)]
    cmd.process_group(0);
    cmd.current_dir(std::env::home_dir().context("Missing home")?)
        .env("PATH", crate::acp_registry::effective_agent_path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    crate::agent_proxy::apply(cmd.as_std_mut(), agent);
    Ok(cmd)
}

pub(super) fn handle(r: Request) -> Result<Value> {
    dispatch(r, installer)
}

fn dispatch(r: Request, build: fn(&str, bool, Option<&str>) -> Result<Command>) -> Result<Value> {
    let adapter = r.adapter;
    let pkgs = packages(&r.agent, adapter)?;
    let registry = resolve_registry(r.mirror, &r.registry)?;
    let mut jobs = JOBS.lock().unwrap_or_else(|e| e.into_inner());
    if r.action != "start" {
        let job = jobs.get(&r.agent).context("Installation not found")?;
        ensure!(job.id == r.job_id, "Installation changed");
        match r.action.as_str() {
            "status" => (),
            "cancel" => job.cancel.cancel(),
            _ => bail!("Unknown install action"),
        }
        return Ok(job.snapshot());
    }
    if let Some(job) = jobs.get(&r.agent) {
        if job.id == r.job_id {
            return Ok(job.snapshot());
        }
        ensure!(job.state != "running", "Installation already running");
    }
    ensure!(
        !r.job_id.is_empty() && r.job_id.len() <= 80,
        "Invalid installation ID"
    );
    let mut cmd = build(&r.agent, adapter, registry.as_deref())?;
    let cancel = CancellationToken::new();
    let mut initial_log = Vec::new();
    if !pkgs.is_empty() {
        let reg_label = registry.as_deref().unwrap_or("https://registry.npmjs.org");
        initial_log.push(format!("Installing {pkgs} (registry: {reg_label})"));
    } else {
        initial_log.push(format!("Installing {} via official installer", r.agent));
    }
    let job = Job {
        id: r.job_id,
        state: "running".into(),
        cancel: cancel.clone(),
        log: initial_log,
        failure: None,
    };
    let snapshot = job.snapshot();
    let mut child = cmd.spawn().context("Cannot start installer")?;
    jobs.insert(r.agent.clone(), job);
    drop(jobs);
    tokio::spawn(async move {
        let mut out = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut err = BufReader::new(child.stderr.take().unwrap()).lines();
        let timeout = tokio::time::sleep(Duration::from_secs(900));
        tokio::pin!(timeout);
        let (mut a, mut b) = (true, true);
        let mut exit_error = None;
        let state = loop {
            let line = tokio::select! {
                _ = cancel.cancelled() => break "cancelled",
                _ = &mut timeout => break "timeout",
                res=out.next_line(),if a=>match res{Ok(Some(s))=>s,_=>{a=false;continue}},
                res=err.next_line(),if b=>match res{Ok(Some(s))=>s,_=>{b=false;continue}},
                status = child.wait(), if !a && !b => {
                    match status {
                        Ok(code) if code.success() => break "succeeded",
                        Ok(code) => exit_error = Some(code.to_string()),
                        Err(_) => exit_error = Some("installer wait failed".into()),
                    }
                    break "failed"
                },
            };
            let fail_code = extract_failure_code(&line);
            let formatted = format_progress_line(&line);
            if fail_code.is_none() && formatted.is_none() {
                continue;
            }
            let mut jobs = JOBS.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(job) = jobs.get_mut(&r.agent) {
                if let Some(code) = fail_code {
                    job.failure = Some(code.into());
                }
                if let Some(entry) = formatted
                    && job.log.last().map(String::as_str) != Some(entry.as_str())
                {
                    if job.log.len() >= MAX_LOG_LINES {
                        job.log.remove(0);
                    }
                    job.log.push(entry);
                }
            }
        };
        if let Some(pid) = child.id() {
            #[cfg(unix)]
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
            }
            #[cfg(windows)]
            let _ = Command::new("taskkill.exe")
                .args(["/F", "/T", "/PID", &pid.to_string()])
                .status()
                .await;
            let _ = child.kill().await;
        }
        let mut final_state = state;
        let mut verified_line = None;
        if state == "succeeded" {
            let agent = r.agent.clone();
            let (ok, summary) = tokio::task::spawn_blocking(move || {
                let ok = crate::acp_registry::refresh_installed_agent(&agent, adapter);
                let summary = ok
                    .then(|| crate::acp_registry::installed_agent_summary(&agent, adapter))
                    .flatten();
                (ok, summary)
            })
            .await
            .unwrap_or((false, None));
            if !ok {
                final_state = "not_found";
            } else if let Some(info) = summary {
                verified_line = Some(format!("Verified: {info}"));
            }
        }
        if let Some(job) = JOBS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&r.agent)
        {
            if let Some(line) = verified_line {
                if job.log.len() >= MAX_LOG_LINES {
                    job.log.remove(0);
                }
                job.log.push(line);
            }
            if job.failure.is_none() {
                job.failure = exit_error;
            }
            job.state = final_state.into();
        }
    });
    Ok(snapshot)
}

fn extract_failure_code(line: &str) -> Option<&'static str> {
    [
        "ENOTCACHED",
        "Unsupported Node.js platform",
        "EACCES",
        "EPERM",
        "ENOSPC",
        "ENOTFOUND",
        "ETIMEDOUT",
        "ECONNRESET",
        "EAI_AGAIN",
        "E404",
        "E403",
        "EBADENGINE",
        "Node.js SHA-256 mismatch",
        "curl: (6)",
        "curl: (22)",
        "curl: (28)",
        "command not found",
        "Permission denied",
    ]
    .into_iter()
    .find(|s| line.contains(s))
}

fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.peek() == Some(&'[') {
                let _ = chars.next();
                for ch in chars.by_ref() {
                    if ('@'..='~').contains(&ch) {
                        break;
                    }
                }
            }
            continue;
        }
        if !c.is_control() || c == '\t' {
            out.push(c);
        }
    }
    out
}

fn sanitize_url_token(token: &str) -> String {
    let Some(scheme_end) = token.find("://") else {
        return token.to_string();
    };
    let scheme = &token[..scheme_end + 3];
    let rest = &token[scheme_end + 3..];
    let no_query = rest.split(['?', '#']).next().unwrap_or(rest);
    let slash_idx = no_query.find('/').unwrap_or(no_query.len());
    let authority = &no_query[..slash_idx];
    let path = &no_query[slash_idx..];
    let clean_host = authority.rsplit('@').next().unwrap_or(authority);
    format!("{scheme}{clean_host}{path}")
}

fn sanitize_log_text(raw: &str, max_len: usize) -> String {
    let mut parts = Vec::new();
    for tok in raw.split_whitespace() {
        let lower = tok.to_ascii_lowercase();
        if lower.contains("_authtoken")
            || lower.contains("authorization")
            || lower.starts_with("npm_")
            || lower.starts_with("ghp_")
            || lower.starts_with("sk-")
        {
            parts.push("[redacted]".to_string());
        } else if tok.contains("://") {
            parts.push(sanitize_url_token(tok));
        } else {
            parts.push(tok.to_string());
        }
    }
    let joined = parts.join(" ");
    if joined.chars().count() <= max_len {
        joined
    } else {
        let truncated: String = joined.chars().take(max_len.saturating_sub(1)).collect();
        format!("{truncated}…")
    }
}

fn format_npm_fetch(line: &str) -> Option<String> {
    // Example: "npm http fetch GET 200 https://registry.npmmirror.com/@agentclientprotocol%2fclaude-agent-acp 312ms (cache revalidated)"
    let rest = line.strip_prefix("npm http fetch ")?.trim();
    let tokens: Vec<&str> = rest.split_whitespace().collect();
    if tokens.is_empty() {
        return Some("npm http fetch".to_string());
    }
    let mut status = "";
    let mut target = "";
    let mut duration = "";
    for &tok in &tokens {
        if status.is_empty() && tok.len() == 3 && tok.bytes().all(|b| b.is_ascii_digit()) {
            status = tok;
        } else if target.is_empty() && tok.contains("://") {
            let clean = sanitize_url_token(tok);
            let after_scheme = clean
                .strip_prefix("https://")
                .or_else(|| clean.strip_prefix("http://"))
                .unwrap_or(&clean);
            if let Some(slash) = after_scheme.find('/') {
                let path = after_scheme[slash + 1..].trim_matches('/');
                if !path.is_empty() {
                    let decoded = path.replace("%2f", "/").replace("%2F", "/");
                    // Tarball URLs look like "@scope/pkg/-/pkg-1.2.3.tgz" -> show "pkg-1.2.3.tgz"
                    let compact = if let Some((_, file)) = decoded.rsplit_once("/-/") {
                        file.to_string()
                    } else {
                        decoded
                    };
                    return Some(format_fetch_line(status, &compact, find_duration(&tokens)));
                }
            }
            target = "registry";
        } else if duration.is_empty()
            && (tok.ends_with("ms") || (tok.ends_with('s') && tok.len() > 1 && tok.as_bytes()[0].is_ascii_digit()))
        {
            duration = tok;
        }
    }
    Some(format_fetch_line(status, target, duration))
}

fn find_duration<'a>(tokens: &[&'a str]) -> &'a str {
    tokens
        .iter()
        .copied()
        .find(|t| {
            t.ends_with("ms")
                || (t.ends_with('s') && t.len() > 1 && t.as_bytes()[0].is_ascii_digit())
        })
        .unwrap_or("")
}

fn format_fetch_line(status: &str, target: &str, duration: &str) -> String {
    let mut out = String::from("npm fetch");
    if !status.is_empty() {
        out.push(' ');
        out.push_str(status);
    }
    if !target.is_empty() {
        out.push(' ');
        let t = if target.chars().count() > 96 {
            let s: String = target.chars().take(95).collect();
            format!("{s}…")
        } else {
            target.to_string()
        };
        out.push_str(&t);
    }
    if !duration.is_empty() {
        out.push_str(" (");
        out.push_str(duration);
        out.push(')');
    }
    out
}

fn format_progress_line(raw: &str) -> Option<String> {
    let cleaned = strip_ansi(raw);
    let line = cleaned.trim();
    if line.is_empty() {
        return None;
    }
    // Suppress high-frequency cache hits that flood the log without useful signal.
    if line.starts_with("npm http cache") || line.starts_with("npm verbose ") {
        return None;
    }
    if line.starts_with("npm http fetch") {
        return format_npm_fetch(line);
    }
    if line.starts_with("npm info ")
        || line.starts_with("npm warn ")
        || line.starts_with("npm WARN ")
        || line.starts_with("npm error ")
        || line.starts_with("npm ERR!")
        || line.starts_with("npm notice ")
    {
        // Skip noisy boilerplate notice lines.
        if line.contains("To update run:") || line.contains("npm notice New ") {
            return None;
        }
        return Some(sanitize_log_text(line, 200));
    }
    if line.starts_with("added ")
        || line.starts_with("changed ")
        || line.starts_with("removed ")
        || line.starts_with("up to date")
        || line.starts_with("Installing Node.js")
        || line.starts_with("v24.")
        || line.starts_with("v22.")
        || line.starts_with("v20.")
    {
        return Some(sanitize_log_text(line, 200));
    }
    if let Some(code) = extract_failure_code(line) {
        let sanitized = sanitize_log_text(line, 200);
        return Some(if sanitized.is_empty() {
            code.to_string()
        } else {
            sanitized
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    #[tokio::test]
    async fn installation_survives_polling_and_stops_its_process_group() {
        fn fake(_: &str, _: bool, _: Option<&str>) -> Result<Command> {
            let mut cmd = Command::new("sh");
            cmd.args([
                "-c",
                "echo 'npm http fetch GET 200 https://user:secret@registry.example.com/@openma%2fpi-acp?token=abc 42ms'; sleep 30",
            ])
            .process_group(0)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
            Ok(cmd)
        }
        let call = |action: &str, id: &str| {
            dispatch(
                Request {
                    agent: "pi".into(),
                    action: action.into(),
                    job_id: id.into(),
                    ..Default::default()
                },
                fake,
            )
        };
        assert_eq!(call("start", "first").unwrap()["state"], "running");
        assert!(call("start", "second").is_err());
        assert!(call("cancel", "second").is_err());
        tokio::time::timeout(Duration::from_secs(4), async {
            while call("status", "first").unwrap()["log"]
                .as_array()
                .unwrap()
                .len()
                < 2
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let log = call("start", "first").unwrap()["log"].clone();
            assert_eq!(log[1], json!("npm fetch 200 @openma/pi-acp (42ms)"));
            call("cancel", "first").unwrap();
            while call("status", "first").unwrap()["state"] == "running" {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(call("start", "first").unwrap()["state"], "cancelled");
        })
        .await
        .unwrap();
    }

    #[test]
    fn only_known_plans_and_safe_progress() {
        assert!(packages("pi; echo test", false).is_err());
        assert!(packages("qoder", true).is_err());
        assert!(packages("pi", false).unwrap().contains("pi-coding-agent@1"));

        // Registry validation
        assert_eq!(validate_registry_url("").unwrap(), None);
        assert_eq!(
            validate_registry_url("https://registry.npmjs.org/").unwrap(),
            None
        );
        assert_eq!(
            validate_registry_url("https://mirrors.cloud.tencent.com/npm/").unwrap(),
            Some("https://mirrors.cloud.tencent.com/npm".to_string())
        );
        assert!(validate_registry_url("https://user:pass@evil.example/npm").is_err());
        assert!(validate_registry_url("https://evil.example/npm?token=1").is_err());
        assert!(validate_registry_url("https://evil.example/npm;rm -rf /").is_err());
        assert!(validate_registry_url("ftp://registry.example.com").is_err());

        // Safe & detailed progress formatting
        assert_eq!(
            format_progress_line("npm http fetch GET 200 https://registry.npmmirror.com/@agentclientprotocol%2fclaude-agent-acp/-/claude-agent-acp-0.120.1.tgz?auth=secret 180ms"),
            Some("npm fetch 200 claude-agent-acp-0.120.1.tgz (180ms)".to_string())
        );
        assert_eq!(format_progress_line("npm http cache https://registry.npmmirror.com/foo"), None);
        assert_eq!(
            format_progress_line("added 42 packages in 4s"),
            Some("added 42 packages in 4s".to_string())
        );
        assert_eq!(
            format_progress_line("npm error E404 Not Found - GET https://user:pw@private.invalid/pkg?k=v"),
            Some("npm error E404 Not Found - GET https://private.invalid/pkg".to_string())
        );
        assert_eq!(format_progress_line("random secret line"), None);
    }
}

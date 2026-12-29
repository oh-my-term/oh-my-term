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

fn installer(agent: &str, adapter: bool, mirror: bool) -> Result<Command> {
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
        if mirror {
            c.arg("--registry=https://registry.npmmirror.com")
                .env("OMT_INSTALL_MIRROR", "1");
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

fn dispatch(r: Request, build: fn(&str, bool, bool) -> Result<Command>) -> Result<Value> {
    let adapter = r.adapter;
    packages(&r.agent, adapter)?;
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
    let mut cmd = build(&r.agent, adapter, r.mirror)?;
    let cancel = CancellationToken::new();
    let job = Job {
        id: r.job_id,
        state: "running".into(),
        cancel: cancel.clone(),
        log: Vec::new(),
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
            // Only report known milestones and error codes, never CLI credentials or registry URLs.
            let Some(label) = milestone(&line) else {
                continue;
            };
            let mut jobs = JOBS.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(job) = jobs.get_mut(&r.agent)
                && job.log.last().map(String::as_str) != Some(label)
            {
                if job.log.len() >= 20 {
                    job.log.remove(0);
                }
                if !label.starts_with("npm ") && !label.starts_with("Installing ") {
                    job.failure = Some(label.into());
                }
                job.log.push(label.into());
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
        if state == "succeeded" {
            let agent = r.agent.clone();
            if !tokio::task::spawn_blocking(move || {
                crate::acp_registry::refresh_installed_agent(&agent, adapter)
            })
            .await
            .unwrap_or(false)
            {
                final_state = "not_found";
            }
        }
        if let Some(job) = JOBS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&r.agent)
        {
            if job.failure.is_none() {
                job.failure = exit_error;
            }
            job.state = final_state.into();
        }
    });
    Ok(snapshot)
}

fn milestone(line: &str) -> Option<&'static str> {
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
        "Installing Node.js",
        "npm http fetch",
        "npm http cache",
        "npm info run",
        "npm info ok",
        "curl: (6)",
        "curl: (22)",
        "curl: (28)",
        "command not found",
        "Permission denied",
    ]
    .into_iter()
    .find(|s| line.contains(s))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    #[tokio::test]
    async fn installation_survives_polling_and_stops_its_process_group() {
        fn fake(_: &str, _: bool, _: bool) -> Result<Command> {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", "echo npm http fetch private; sleep 30"])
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
                .is_empty()
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(
                call("start", "first").unwrap()["log"],
                json!(["npm http fetch"])
            );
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
        assert_eq!(
            milestone("npm http fetch https://private.invalid"),
            Some("npm http fetch")
        );
        assert_eq!(milestone("secret"), None);
    }
}

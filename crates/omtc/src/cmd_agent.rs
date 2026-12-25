//! `omtc agent` subcommand — launch interactive CLI coding agents (`claude`,
//! `codex`, `pi`, `opencode`, `agy`, `qoder`) using saved LLM provider profiles
//! through `omtc`'s zero-secret-leak local loopback proxy.

use std::process::Command;

use crate::{acp_registry, llm_proxy};

fn print_agent_usage() {
    eprintln!(
        "Usage:\n\
         \x20 omtc agent list\n\
         \x20 omtc agent <agent> [-p|--provider <id>] [-m|--model <id>] [-- <agent-args...>]\n\
         \x20 omtc agent run <agent> [-p|--provider <id>] [-m|--model <id>] [-- <agent-args...>]\n\
         \n\
         Supported <agent> values:\n\
         \x20 claude (claude-code), codex, pi, opencode, agy (antigravity), qoder\n\
         \n\
         Examples:\n\
         \x20 omtc agent claude -p deepseek\n\
         \x20 omtc agent claude -p deepseek -m deepseek-v4.1-flash -- --continue\n\
         \x20 omtc agent codex -p openrouter -m gpt-5.4\n\
         \x20 omtc agent list"
    );
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedAgentCli {
    agent_id: String,
    binary_candidates: Vec<&'static str>,
    provider_id: Option<String>,
    model_id: Option<String>,
    pass_args: Vec<String>,
}

fn canonical_cli_agent(raw: &str) -> Result<(&'static str, Vec<&'static str>), String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "claude" | "claude-code" => Ok(("claude-code", vec!["claude"])),
        "codex" => Ok(("codex", vec!["codex"])),
        "pi" => Ok(("pi", vec!["pi"])),
        "opencode" => Ok(("opencode", vec!["opencode"])),
        "agy" | "antigravity" => Ok(("antigravity", vec!["agy"])),
        "qoder" | "qodercli" => Ok(("qoder", vec!["qodercli", "qoder"])),
        other => Err(format!(
            "unsupported agent {other:?} (expected: claude, codex, pi, opencode, agy, qoder)"
        )),
    }
}

fn parse_agent_cli_args(args: &[String]) -> Result<ParsedAgentCli, String> {
    let mut slice = args;
    if slice.first().map(String::as_str) == Some("run") {
        slice = &slice[1..];
    }
    let mut agent_raw: Option<String> = None;
    let mut provider_id: Option<String> = None;
    let mut model_id: Option<String> = None;
    let mut pass_args: Vec<String> = Vec::new();
    let mut i = 0;
    while i < slice.len() {
        let arg = slice[i].as_str();
        if arg == "--" {
            pass_args.extend(slice[i + 1..].iter().cloned());
            break;
        }
        if matches!(arg, "-p" | "--provider") {
            let Some(val) = slice.get(i + 1) else {
                return Err(format!("{arg} requires a provider ID"));
            };
            provider_id = Some(val.trim().to_string());
            i += 2;
            continue;
        }
        if let Some(val) = arg.strip_prefix("--provider=") {
            provider_id = Some(val.trim().to_string());
            i += 1;
            continue;
        }
        if matches!(arg, "-m" | "--model") {
            let Some(val) = slice.get(i + 1) else {
                return Err(format!("{arg} requires a model ID"));
            };
            model_id = Some(val.trim().to_string());
            i += 2;
            continue;
        }
        if let Some(val) = arg.strip_prefix("--model=") {
            model_id = Some(val.trim().to_string());
            i += 1;
            continue;
        }
        if agent_raw.is_none() && !arg.starts_with('-') {
            agent_raw = Some(arg.to_string());
            i += 1;
            continue;
        }
        pass_args.push(slice[i].clone());
        i += 1;
    }
    let agent_name = agent_raw.ok_or_else(|| "missing <agent> argument".to_string())?;
    let (agent_id, binary_candidates) = canonical_cli_agent(&agent_name)?;
    Ok(ParsedAgentCli {
        agent_id: agent_id.to_string(),
        binary_candidates,
        provider_id: provider_id.filter(|s| !s.is_empty()),
        model_id: model_id.filter(|s| !s.is_empty()),
        pass_args,
    })
}

fn cmd_agent_list() {
    println!("Available CLI agents:");
    for (id, bins) in [
        ("claude", &["claude"][..]),
        ("codex", &["codex"][..]),
        ("pi", &["pi"][..]),
        ("opencode", &["opencode"][..]),
        ("agy", &["agy"][..]),
        ("qoder", &["qodercli", "qoder"][..]),
    ] {
        let found = bins.iter().find_map(|b| acp_registry::find_executable(b));
        match found {
            Some(path) => println!("  - {:10} [ready]   {}", id, path.display()),
            None => println!("  - {:10} [missing]", id),
        }
    }
    let providers = llm_proxy::discover_public_providers();
    println!(
        "\nConfigured LLM providers ({}):",
        llm_proxy::default_providers_path().display()
    );
    if providers.is_empty() {
        println!("  (none — add via Device Settings -> Agent or `omtc llm add`)");
    } else {
        for p in providers {
            let model_str = if !p.models.is_empty() {
                p.models
                    .iter()
                    .map(|m| m.id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            } else {
                p.default_model.unwrap_or_else(|| "-".into())
            };
            println!(
                "  - {:14} {:10} [{}]  models: {}",
                p.id, p.protocol, p.source, model_str
            );
        }
    }
}

pub(crate) async fn cmd_agent(args: &[String]) {
    let first = args.first().map(String::as_str).unwrap_or("--help");
    if matches!(first, "-h" | "--help" | "help") {
        print_agent_usage();
        return;
    }
    if matches!(first, "list" | "ls") {
        cmd_agent_list();
        return;
    }

    let parsed = match parse_agent_cli_args(args) {
        Ok(p) => p,
        Err(err) => {
            eprintln!("Error: {err}");
            print_agent_usage();
            std::process::exit(2);
        }
    };

    let Some(bin_path) = parsed
        .binary_candidates
        .iter()
        .find_map(|b| acp_registry::find_executable(b))
    else {
        eprintln!(
            "Error: CLI binary for agent {:?} not found in PATH (tried: {})",
            parsed.agent_id,
            parsed.binary_candidates.join(", ")
        );
        std::process::exit(127);
    };

    let mut cmd = Command::new(&bin_path);
    let spawn_path = acp_registry::effective_agent_path_for_program(
        &bin_path,
        &acp_registry::effective_agent_path(),
    );
    cmd.env("PATH", spawn_path);
    crate::agent_proxy::apply(&mut cmd, &parsed.agent_id);
    if parsed.agent_id == "codex" {
        cmd.env("OMT_CODEX_EXECUTABLE", &bin_path);
    }

    let mut active_lease: Option<(std::sync::Arc<llm_proxy::LlmProxy>, String)> = None;
    if let Some(ref pid) = parsed.provider_id {
        let provider = match llm_proxy::resolve_provider_for_agent(pid, &parsed.agent_id) {
            Ok(p) => p,
            Err(err) => {
                eprintln!("Error: {err}");
                std::process::exit(2);
            }
        };
        let proxy = match llm_proxy::LlmProxy::start().await {
            Ok(p) => p,
            Err(err) => {
                eprintln!("Error: failed to start local LLM proxy: {err}");
                std::process::exit(1);
            }
        };
        let lease_sid = format!(
            "cli-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );
        let selected_model = parsed.model_id.as_deref().map(|m| {
            if matches!(parsed.agent_id.as_str(), "pi" | "opencode" | "qoder")
                && !m.starts_with("omt-proxy/")
            {
                format!("omt-proxy/{m}")
            } else {
                m.to_string()
            }
        });
        let binding = match proxy.bind_session_lease_for_agent(
            &lease_sid,
            &parsed.agent_id,
            provider,
            selected_model.as_deref(),
            &cmd,
        ) {
            Ok(b) => b,
            Err(err) => {
                eprintln!("Error: {err}");
                std::process::exit(1);
            }
        };
        llm_proxy::strip_proxy_env(&mut cmd);
        for (k, v) in &binding.env {
            cmd.env(k, v);
        }
        if !binding.args.is_empty() {
            cmd.args(&binding.args);
        }
        if parsed.agent_id == "claude-code"
            && let Some(model_val) = binding.env.get("ANTHROPIC_MODEL")
            && !parsed.pass_args.iter().any(|a| a == "--model" || a.starts_with("--model="))
        {
            cmd.arg("--model").arg(model_val);
        }
        active_lease = Some((proxy, binding.token));
    } else if let Some(ref model_id) = parsed.model_id
        && !parsed.pass_args.iter().any(|a| a == "--model" || a.starts_with("--model="))
    {
        cmd.arg("--model").arg(model_id);
    }

    cmd.args(&parsed.pass_args);

    #[cfg(unix)]
    unsafe {
        // Let the interactive child receive Ctrl+C directly while parent waits.
        libc::signal(libc::SIGINT, libc::SIG_IGN);
    }

    let status = match cmd.status() {
        Ok(s) => s,
        Err(err) => {
            eprintln!("Error: failed to launch {}: {err}", bin_path.display());
            if let Some((proxy, token)) = active_lease {
                proxy.revoke_session(&token);
            }
            std::process::exit(1);
        }
    };

    if let Some((proxy, token)) = active_lease {
        proxy.revoke_session(&token);
    }

    std::process::exit(status.code().unwrap_or(1));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_agent_cli_with_provider_model_and_passthrough_args() {
        let args: Vec<String> = [
            "claude",
            "-p",
            "deepseek",
            "--model=deepseek-v4.1-flash",
            "--",
            "--continue",
            "-p",
            "hello",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let parsed = parse_agent_cli_args(&args).unwrap();
        assert_eq!(parsed.agent_id, "claude-code");
        assert_eq!(parsed.provider_id.as_deref(), Some("deepseek"));
        assert_eq!(parsed.model_id.as_deref(), Some("deepseek-v4.1-flash"));
        assert_eq!(parsed.pass_args, vec!["--continue", "-p", "hello"]);
    }

    #[test]
    fn parses_explicit_run_subcommand() {
        let args: Vec<String> = ["run", "codex", "--provider", "openrouter", "-m", "gpt-5.4"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let parsed = parse_agent_cli_args(&args).unwrap();
        assert_eq!(parsed.agent_id, "codex");
        assert_eq!(parsed.provider_id.as_deref(), Some("openrouter"));
        assert_eq!(parsed.model_id.as_deref(), Some("gpt-5.4"));
        assert!(parsed.pass_args.is_empty());
    }
}

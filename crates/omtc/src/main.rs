mod acp;
mod device_paths;
mod acp_history_replay;
mod acp_policy;
mod acp_quota;
mod acp_registry;
mod agent_proxy;
mod agent_resources;
mod autostart;
mod cli_util;
mod cli_help;
mod derp_config;
mod cmd_agent;
mod cmd_attach;
mod cmd_device;
mod cmd_init;
mod cmd_internal;
mod cmd_lifecycle;
mod cmd_mode;
mod launch;
mod cmd_passwd;
mod cmd_proxy;
mod cmd_pty_holder;
mod holder_sessions;
mod cmd_re_register;
mod cmd_register;
mod cmd_tailscale;
mod cmd_takeover;
mod cmd_terminal;
mod device_catalog;
mod device_exec;
mod device_store;
mod cmd_tofu_code;
mod cmd_uninstall;
mod cmd_upgrade;
mod crash_report;
mod daemon_ctl;
mod detached_spawn;
mod holder_seat;
mod launcher_gate;
mod llm_proxy;
mod chat_to_responses_bridge;
mod responses_bridge;
mod runtime;
mod takeover_lock;
mod takeover_pipe;
mod term_raw;

/// Whether this invocation is a long-lived daemon spelling that must survive
/// its launching console.
#[cfg(any(windows, test))]
fn daemon_stdio_spelling(args: &[String], takeover_worker: bool) -> bool {
    // The short-lived supervisor reports its verdict to the upgrader through
    // these pipes. Only the worker outlives the invoking console.
    if args.get(1).is_some_and(|cmd| cmd == "takeover") {
        return takeover_worker;
    }
    matches!(
        args.get(1).map(String::as_str),
        Some("start") | Some("omtc-holder") | Some("pty-holder")
    )
}

/// A transport (start/takeover/pty-holder) may outlive the console it was
/// launched from — an ssh session that closes, a cmd window the user closes.
/// Its stdout/stderr then become a dead pipe, and the next `println!` panics
/// with "failed printing to stderr: os error 232", silently killing the
/// device (the windows rig rig transport found dead in terminal-crash.json
/// 2026-09-11; reproduced by closing the ssh session that started it).
///
/// Before ANY stdout/stderr write in this process: when the std handles are
/// NOT a real console (pipes or redirects — exactly the detached/remote
/// contexts), repoint them to the launcher's autostart.log (append), the same
/// file the launcher gives launcher-spawned slots. An interactive console is
/// left untouched, so a foreground `omtc start` keeps its Ctrl+C notice.
///
/// Must run before the first write: std caches the OS handle on first use.
#[cfg(windows)]
fn repoint_daemon_stdio_if_detached(args: &[String]) {
    use std::os::windows::io::IntoRawHandle;
    use windows_sys::Win32::System::Console::{
        GetConsoleMode, GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
    };
    let takeover_worker = std::env::var("OMT_TAKEOVER_WORKER_HANDLE")
        .ok()
        .and_then(|value| value.parse::<isize>().ok())
        .is_some();
    if !daemon_stdio_spelling(args, takeover_worker) {
        return;
    }
    let is_console = |which: u32| unsafe {
        let mut mode = 0u32;
        GetConsoleMode(GetStdHandle(which), &mut mode) != 0
    };
    if is_console(STD_OUTPUT_HANDLE) || is_console(STD_ERROR_HANDLE) {
        return;
    }
    let Ok(log_out) = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(omt_common::paths::autostart_log_path())
    else {
        return;
    };
    let Ok(log_err) = log_out.try_clone() else {
        return;
    };
    unsafe {
        SetStdHandle(STD_OUTPUT_HANDLE, log_out.into_raw_handle());
        SetStdHandle(STD_ERROR_HANDLE, log_err.into_raw_handle());
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        cli_help::print_usage();
        std::process::exit(1);
    }

    let command = args[1].as_str();
    if matches!(command, "help" | "-h" | "--help") {
        return cli_help::cmd_help(&args[2..]);
    }
    if command == "uninstall" {
        match &args[2..] {
            [] => {}
            [help] if matches!(help.as_str(), "-h" | "--help") => {
                return cli_help::cmd_help(&args[1..2]);
            }
            _ => {
                eprintln!("omtc uninstall takes no arguments. See `omtc help uninstall`.");
                std::process::exit(2);
            }
        }
    }
    let subcommand = args.get(2).map(String::as_str);
    let parses_help = match (command, subcommand) {
        ("register", _)
        | ("device", _)
        | ("mode", Some("omts" | "server" | "direct" | "local" | "tailscale" | "ts"))
        | ("tailscale" | "ts", Some("test" | "probe" | "set-derp")) => true,
        ("llm", Some("add" | "update")) => !matches!(args.get(3).map(String::as_str), Some("-h" | "--help")),
        _ => false,
    };
    if !parses_help && args[2..].iter().any(|arg| matches!(arg.as_str(), "-h" | "--help")) {
        return cli_help::cmd_help(&args[1..2]);
    }
    #[cfg(windows)]
    repoint_daemon_stdio_if_detached(&args);

    crash_report::install_terminal_crash_hook(&crash_report::crash_context_for_args(&args));

    // Export the alive-session cap from the config snapshot BEFORE any
    // thread exists (env mutation is not thread-safe once the tokio runtime
    // has spawned its workers). The holder child prefers this value over
    // client.conf, so a failed config persistence cannot leave the two
    // create gates (transport forward path vs holder spawn gate) on
    // different snapshots. Covers the transport-spawning commands including
    // their pre-3.43 `omtc terminal daemon|takeover` spellings (remapped
    // later, inside async_main — too late for a pre-thread export).
    let spawns_transport = matches!(args[1].as_str(), "start" | "takeover" | "restart")
        || (args[1] == "terminal"
            && matches!(
                args.get(2).map(String::as_str),
                Some("daemon") | Some("takeover")
            ));
    if spawns_transport {
        let cap = crate::cli_util::peek_effective_max_alive_sessions();
        // SAFETY: single-threaded here — the tokio runtime below does not
        // exist yet and no other thread has been spawned.
        unsafe {
            std::env::set_var("OMT_MAX_ALIVE_SESSIONS", cap.to_string());
        }
    }

    // Sync-only commands: no tokio needed
    match args[1].as_str() {
        "version" => {
            println!("{}", current_client_version());
            return;
        }
        // gitea#9: password auth opt-in. Pure std — no tokio runtime, no
        // daemon. Reads the password twice from the TTY, stores argon2id
        // OPAQUE record in ~/.omt/passwd + setup in ~/.omt/pake-setup (gitea#25).
        "passwd" => {
            cmd_passwd::cmd_passwd(&args[2..]);
            return;
        }
        // #622 P3: WS-leg proxy mode in client.conf — pure std, no tokio.
        "proxy" => {
            cmd_proxy::cmd_proxy(&args[2..]);
            return;
        }
        "omtc-holder" | "pty-holder" => {
            init_tracing();
            cmd_pty_holder::cmd_pty_holder();
            return;
        }
        #[cfg(unix)]
        "internal" if args.get(2).map(String::as_str) == Some("exec") => {
            device_exec::run_internal_exec_helper();
            return;
        }
        _ => {}
    }

    // Async commands: need tokio runtime
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(async_main(args));
}

/// Return the current on-disk client version.
///
/// Normally this is `omt_common::version::CLIENT` verbatim. In debug
/// builds, the `OMT_FORCE_VERSION` env var overrides the reported version
/// — used by `tests/omtc_upgrade_through_prefix.sh` (Amendment D) to
/// exercise the upgrade path end-to-end without rebuilding an older
/// binary. Release builds IGNORE the env var so it can never be abused to
/// mis-report the running client's version in the field.
pub(crate) fn current_client_version() -> String {
    #[cfg(debug_assertions)]
    {
        if let Ok(v) = std::env::var("OMT_FORCE_VERSION") {
            let t = v.trim();
            if !t.is_empty() {
                return t.to_string();
            }
        }
    }
    omt_common::version::CLIENT_BUILD.to_string()
}

async fn async_main(mut args: Vec<String>) {
    // Install rustls crypto provider (required for TLS on all platforms)
    let _ = rustls::crypto::ring::default_provider().install_default();
    init_tracing();

    // Pre-3.43 autostart entries and scripts still exec `omtc terminal
    // daemon|start|takeover`. Without this bridge the first old-spelling
    // invocation (typically cron, every minute) would just print usage and
    // leave the device offline forever. Forward to the new command AND
    // rewrite the entry so the migration is self-healing. The remap can fire
    // at most once — new spellings do not match the legacy pattern.
    if let Some((remapped, consume)) = remap_legacy_terminal_args(&args) {
        eprintln!(
            "omtc: 'terminal {}' was replaced by '{}' in 3.43.0 — migrating autostart entries",
            args[2], remapped[0]
        );
        autostart::migrate_legacy_spelling();
        let mut forwarded = vec![args[0].clone()];
        forwarded.extend(remapped);
        forwarded.extend_from_slice(&args[consume..]);
        args = forwarded;
    }

    match args[1].as_str() {
        "start" => cmd_lifecycle::cmd_start(&args[2..]).await,
        "stop" => cmd_lifecycle::cmd_stop(&args[2..]),
        "takeover" => cmd_lifecycle::cmd_takeover(&args[2..]).await,
        "restart" => cmd_lifecycle::cmd_restart(&args[2..]),
        "resume" => cmd_lifecycle::cmd_resume(),
        "status" => cmd_lifecycle::cmd_status().await,
        "ls" => cmd_attach::cmd_ls().await,
        "attach" => cmd_attach::cmd_attach(&args[2..]).await,
        "device" => cmd_device::cmd_device(&args[2..]).await,
        "register" => cmd_register::cmd_register(&args[2..]).await,
        "mode" => cmd_mode::cmd_mode(&args[2..]).await,
        "tailscale" | "ts" => cmd_tailscale::cmd_tailscale(&args[2..]).await,
        "acp" => cmd_acp_cli(&args[2..]),
        "agent" => cmd_agent::cmd_agent(&args[2..]).await,
        "llm" => cmd_llm_cli(&args[2..]),
        "deregister" => cmd_mode::cmd_deregister(&args[2..]).await,
        "upgrade" | "force-self-update" => cmd_upgrade::cmd_upgrade().await,
        "uninstall" => cmd_uninstall::cmd_uninstall().await,
        "init" => cmd_init::cmd_init(&args[2..]).await,
        "re-register" => cmd_re_register::cmd_re_register().await,
        "autostart" => autostart::cmd_autostart(&args[2..]).await,
        "tofu" => cmd_tofu_code::cmd_tofu(&args[2..]).await,
        "tofu-code" => cmd_tofu_code::cmd_tofu_code_dry_run(&args[2..]).await,
        "internal" => cmd_internal::cmd_internal(&args).await,
        _ => {
            cli_help::print_usage();
            std::process::exit(1);
        }
    }
}

fn cmd_acp_cli(args: &[String]) {
    let sub = args.first().map(String::as_str).unwrap_or("agents");
    match sub {
        "agents" | "list" | "ls" => {
            let as_json = args.iter().any(|a| a == "--json");
            let agents = acp_registry::discover_agents_uncached();
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&agents).unwrap_or_else(|_| "[]".into())
                );
                return;
            }
            println!(
                "ACP agents (custom config: {}):",
                acp_registry::default_acp_agents_config_path().display()
            );
            for a in agents {
                let status = if a.available { "ready" } else { "missing" };
                let cmdline = if a.args.is_empty() {
                    a.command.clone()
                } else {
                    format!("{} {}", a.command, a.args.join(" "))
                };
                if a.available {
                    println!("  - {:12} {:14} [{} / {}]  {}", a.id, a.name, status, a.source, cmdline);
                } else {
                    println!(
                        "  - {:12} {:14} [{}]  {}",
                        a.id, a.name, status, a.install_hint
                    );
                }
            }
        }
        _ => {
            eprintln!("Usage: omtc acp agents [--json]");
            std::process::exit(2);
        }
    }
}

fn cmd_llm_cli(args: &[String]) {
    let sub = args.first().map(String::as_str).unwrap_or("list");
    let path = llm_proxy::default_providers_path();
    match sub {
        "list" | "ls" => {
            let as_json = args.iter().any(|a| a == "--json");
            let providers = llm_proxy::discover_public_providers();
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&providers).unwrap_or_else(|_| "[]".into())
                );
                return;
            }
            println!("LLM providers (config: {}):", path.display());
            if providers.is_empty() {
                println!("  (none configured — run `omtc llm add <id> --url <url> --api-key <key>`)");
                return;
            }
            for p in providers {
                let model = p.default_model.as_deref().unwrap_or("-");
                let ctx = p
                    .max_context_window
                    .map(|n| format!("{n} tok"))
                    .unwrap_or_else(|| "-".into());
                println!(
                    "  - {:16} {:10} model={:24} ctx={:12} [{}]",
                    p.id, p.protocol, model, ctx, p.source
                );
            }
        }
        "add" | "update" => {
            let Some(raw_id) = args.get(1) else {
                eprintln!(
                    "Usage: omtc llm {sub} <id> --url <url> --api-key <key> [--protocol anthropic|openai] [--model <model>] [--max-context-window <tokens>] [--name <name>] [--env K=V]"
                );
                std::process::exit(2);
            };
            let id = match llm_proxy::validate_provider_id(raw_id) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("Error: {e}");
                    std::process::exit(2);
                }
            };
            let mut url_opt: Option<String> = None;
            let mut key_opt: Option<String> = None;
            let mut proto_opt: Option<String> = None;
            let mut model_opt: Option<Option<String>> = None;
            let mut ctx_opt: Option<Option<u64>> = None;
            let mut name_opt: Option<String> = None;
            let mut extra_env: std::collections::HashMap<String, String> =
                std::collections::HashMap::new();
            let mut i = 2;
            while i < args.len() {
                match args[i].as_str() {
                    "-h" | "--help" => return cli_help::cmd_help(&["llm".into()]),
                    "--url" => {
                        url_opt = args.get(i + 1).cloned();
                        i += 2;
                    }
                    "--api-key" | "--token" => {
                        key_opt = args.get(i + 1).cloned();
                        i += 2;
                    }
                    "--protocol" => {
                        proto_opt = args.get(i + 1).cloned();
                        i += 2;
                    }
                    "--model" => {
                        model_opt = Some(args.get(i + 1).cloned());
                        i += 2;
                    }
                    "--no-model" => {
                        model_opt = Some(None);
                        i += 1;
                    }
                    "--max-context-window" | "--auto-compact-window" => {
                        let parsed = args
                            .get(i + 1)
                            .and_then(|s| s.parse::<u64>().ok())
                            .filter(|&n| n > 0);
                        if parsed.is_none() {
                            eprintln!("Error: --max-context-window must be a positive integer");
                            std::process::exit(2);
                        }
                        ctx_opt = Some(parsed);
                        i += 2;
                    }
                    "--no-max-context-window" => {
                        ctx_opt = Some(None);
                        i += 1;
                    }
                    "--name" => {
                        name_opt = args.get(i + 1).cloned();
                        i += 2;
                    }
                    "--env" => {
                        if let Some(kv) = args.get(i + 1)
                            && let Some((k, v)) = kv.split_once('=')
                        {
                            extra_env.insert(k.trim().to_string(), v.to_string());
                        }
                        i += 2;
                    }
                    other => {
                        eprintln!("Error: unknown option {other:?}");
                        std::process::exit(2);
                    }
                }
            }

            let mut store = llm_proxy::load_providers_from(&path);
            let existing = store.providers.iter().position(|p| p.id == id);
            if sub == "update" && existing.is_none() {
                eprintln!("Error: LLM provider {id:?} not found in {}", path.display());
                std::process::exit(1);
            }
            let mut entry = existing
                .map(|idx| store.providers[idx].clone())
                .unwrap_or_else(|| llm_proxy::LlmProviderConfig {
                    id: id.clone(),
                    name: id.clone(),
                    protocol: llm_proxy::LlmProtocol::Anthropic,
                    base_url: String::new(),
                    api_key: String::new(),
                    default_model: None,
                    max_context_window: None,
                    models: Vec::new(),
                    custom_headers: std::collections::HashMap::new(),
                    extra_env: std::collections::HashMap::new(),
                    extra_args: Vec::new(),
                    agents: Vec::new(),
                    source: "local".into(),
                });
            if let Some(u) = url_opt {
                match llm_proxy::validate_provider_base_url(&u) {
                    Ok(v) => entry.base_url = v,
                    Err(e) => {
                        eprintln!("Error: {e}");
                        std::process::exit(2);
                    }
                }
            }
            if let Some(k) = key_opt {
                entry.api_key = k.trim().to_string();
            }
            if let Some(p) = proto_opt {
                match llm_proxy::LlmProtocol::parse(&p) {
                    Ok(v) => entry.protocol = v,
                    Err(e) => {
                        eprintln!("Error: {e}");
                        std::process::exit(2);
                    }
                }
            }
            if let Some(m) = model_opt {
                entry.default_model = m.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
            }
            if let Some(c) = ctx_opt {
                entry.max_context_window = c;
            }
            if let Some(n) = name_opt
                && !n.trim().is_empty()
            {
                entry.name = n.trim().to_string();
            }
            for (k, v) in extra_env {
                entry.extra_env.insert(k, v);
            }
            if entry.base_url.is_empty() || entry.api_key.is_empty() {
                eprintln!("Error: --url and --api-key are required");
                std::process::exit(2);
            }
            if let Some(idx) = existing {
                store.providers[idx] = entry;
            } else {
                store.providers.push(entry);
            }
            if let Err(e) = llm_proxy::save_providers_to(&path, &store) {
                eprintln!("Error: {e}");
                std::process::exit(1);
            }
            println!("Saved LLM provider '{}' in {}", id, path.display());
        }
        "remove" | "rm" | "delete" => {
            let Some(raw_id) = args.get(1) else {
                eprintln!("Usage: omtc llm remove <id>");
                std::process::exit(2);
            };
            let mut store = llm_proxy::load_providers_from(&path);
            let before = store.providers.len();
            store.providers.retain(|p| p.id != raw_id.trim());
            if store.providers.len() == before {
                eprintln!("Error: LLM provider {:?} not found", raw_id);
                std::process::exit(1);
            }
            if let Err(e) = llm_proxy::save_providers_to(&path, &store) {
                eprintln!("Error: {e}");
                std::process::exit(1);
            }
            println!("Removed LLM provider '{}'", raw_id.trim());
        }
        _ => {
            eprintln!("Usage: omtc llm <list|add|update|remove> ...");
            std::process::exit(2);
        }
    }
}

/// Map a legacy `omtc terminal <sub>` argv onto the new top-level spelling.
/// Returns (replacement argv without argv[0], how many leading args to
/// consume) — the remainder (flags like `--identity`) is preserved.
fn remap_legacy_terminal_args(args: &[String]) -> Option<(Vec<String>, usize)> {
    if args.len() < 3 || args[1] != "terminal" {
        return None;
    }
    match args[2].as_str() {
        // `terminal daemon` → start; its management subverbs map onto the new
        // commands with their original no-prompt semantics (-y).
        "daemon" => match args.get(3).map(String::as_str) {
            None => Some((vec!["start".to_string()], 3)),
            Some("list") => Some((vec!["status".to_string()], 4)),
            Some("kill") => Some((vec!["stop".to_string(), "-y".to_string()], 4)),
            Some("restart") => Some((vec!["restart".to_string(), "-y".to_string()], 4)),
            // Unknown daemon subverb: don't guess — let usage handle it.
            Some(_) => None,
        },
        "takeover" => Some((vec!["takeover".to_string()], 3)),
        // `terminal start` was the REST one-shot helper → `internal start`.
        "start" => Some((vec!["internal".to_string(), "start".to_string()], 3)),
        _ => None,
    }
}

fn init_tracing() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        // Logs go to stderr so stdout stays machine-parseable (`omtc init`
        // prints trust codes that installers read; autostart merges both
        // streams into the same log file, so nothing is lost there).
        .with_writer(std::io::stderr)
        .init();
}

#[cfg(test)]
mod legacy_argv_bridge_tests {
    use super::remap_legacy_terminal_args;

    fn argv(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn legacy_transport_spellings_map_to_new_commands() {
        assert_eq!(
            remap_legacy_terminal_args(&argv(&["omtc", "terminal", "daemon"])),
            Some((vec!["start".to_string()], 3))
        );
        assert_eq!(
            remap_legacy_terminal_args(&argv(&["omtc", "terminal", "takeover"])),
            Some((vec!["takeover".to_string()], 3))
        );
        // The REST one-shot helper moved under `internal`.
        assert_eq!(
            remap_legacy_terminal_args(&argv(&["omtc", "terminal", "start"])),
            Some((vec!["internal".to_string(), "start".to_string()], 3))
        );
    }

    #[test]
    fn legacy_daemon_management_subverbs_map_with_no_prompt_semantics() {
        assert_eq!(
            remap_legacy_terminal_args(&argv(&["omtc", "terminal", "daemon", "list"])),
            Some((vec!["status".to_string()], 4))
        );
        // kill/restart kept their original non-interactive semantics.
        assert_eq!(
            remap_legacy_terminal_args(&argv(&["omtc", "terminal", "daemon", "kill"])),
            Some((vec!["stop".to_string(), "-y".to_string()], 4))
        );
        assert_eq!(
            remap_legacy_terminal_args(&argv(&["omtc", "terminal", "daemon", "restart", "--all"])),
            Some((vec!["restart".to_string(), "-y".to_string()], 4))
        );
    }

    #[test]
    fn non_legacy_argv_is_not_remapped() {
        assert_eq!(remap_legacy_terminal_args(&argv(&["omtc", "start"])), None);
        assert_eq!(
            remap_legacy_terminal_args(&argv(&["omtc", "terminal"])),
            None
        );
        assert_eq!(
            remap_legacy_terminal_args(&argv(&["omtc", "terminal", "bogus"])),
            None
        );
    }

    #[test]
    fn daemon_stdio_repoint_covers_daemon_spellings_only() {
        // The long-lived daemons must survive their launching console; every
        // interactive/short-lived spelling must keep the real console.
        let argv = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<String>>();
        for cmd in ["start", "pty-holder", "omtc-holder"] {
            assert!(super::daemon_stdio_spelling(&argv(&["omtc", cmd]), false));
        }
        let takeover = argv(&["omtc", "takeover", "--keep-holder"]);
        assert!(!super::daemon_stdio_spelling(&takeover, false));
        assert!(super::daemon_stdio_spelling(&takeover, true));
        for interactive in ["attach", "status", "ls", "stop", "restart", "upgrade"] {
            assert!(
                !super::daemon_stdio_spelling(&argv(&["omtc", interactive]), false),
                "{interactive} must keep its console stdio"
            );
        }
    }
}

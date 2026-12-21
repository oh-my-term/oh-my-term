// ---------------------------------------------------------------------------
// internal subcommands (invoked by install.sh / other internal tooling)
// ---------------------------------------------------------------------------

use crate::cli_util::{load_config_or_exit, resolve_server};

/// `omtc internal <subcommand>` — implementation-detail commands. These are
/// NOT stable user-facing interfaces; they may change between omtc versions.
pub(crate) async fn cmd_internal(args: &[String]) {
    let sub = args.get(2).map(String::as_str).unwrap_or("");
    match sub {
        "" => {
            eprintln!("usage: omtc internal <subcommand>");
            std::process::exit(2);
        }
        "holder-version" => {
            println!("{}", omt_common::version::HOLDER);
        }
        // Asked by the PREVIOUS binary's `omtc upgrade` right after it
        // installed this one (issue #16, codex round 6): what this binary's
        // clients can do with the running pty-holder is for this binary to
        // say — the upgrader's own compatibility range is the old one.
        "holder-upgrade" => cmd_internal_holder_upgrade(&args[3..]),
        // Legacy `omtc terminal start`: create one REST session with a read
        // token and print the result. Dev/test helper — browsers create
        // sessions through the encrypted TypeCreate path in production.
        "start" => cmd_internal_start(&args[3..]).await,
        other => {
            eprintln!("unknown internal subcommand: {other}");
            std::process::exit(2);
        }
    }
}

/// `omtc internal holder-upgrade [--holder-running] [--recorded=<version>]
/// [--restart-holder]` → one JSON [`crate::cmd_upgrade::HolderUpgradePlan`]
/// on stdout: what THIS binary's `omtc upgrade` does about a running
/// pty-holder (see `cmd_upgrade::holder_upgrade_plan_of`). Without
/// `--holder-running` there is nothing to decide.
///
/// The flags are parsed here rather than by a shared parser on purpose: the
/// caller is another build of this very program, and the three fixed
/// spellings are all the interface there is.
fn cmd_internal_holder_upgrade(args: &[String]) {
    let mut holder_running = false;
    let mut recorded: Option<String> = None;
    let mut restart_requested = false;
    let mut bad = None;
    for arg in args {
        if arg == "--holder-running" {
            holder_running = true;
        } else if arg == "--restart-holder" {
            restart_requested = true;
        } else if let Some(version) = arg.strip_prefix("--recorded=") {
            recorded = Some(version.to_string());
        } else {
            bad = Some(arg.clone());
        }
    }
    if let Some(bad) = bad {
        eprintln!("omtc internal holder-upgrade: unknown argument: {bad}");
        std::process::exit(2);
    }
    let plan = crate::cmd_upgrade::holder_upgrade_plan(holder_running, recorded.as_deref(), restart_requested);
    println!("{}", serde_json::to_string(&plan).expect("the plan serialises"));
}

async fn cmd_internal_start(args: &[String]) {
    let mut read_token = String::new();
    let mut cmd_parts: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        if args[i] == "--read-token" {
            if i + 1 >= args.len() {
                eprintln!("Error: --read-token requires a value");
                std::process::exit(1);
            }
            read_token = args[i + 1].clone();
            i += 2;
        } else {
            cmd_parts = args[i..].to_vec();
            break;
        }
    }

    if cmd_parts.is_empty() {
        eprintln!("Usage: omtc internal start [--read-token <token>] <cmd> [args...]");
        std::process::exit(1);
    }
    if read_token.is_empty() {
        eprintln!("Error: --read-token is required");
        std::process::exit(1);
    }

    let cfg = load_config_or_exit();
    let server_url = resolve_server(&cfg);
    let api = omtc_lib::api::ApiClient::new(&server_url, "");

    let args_json = serde_json::to_string(&cmd_parts[1..]).unwrap_or_default();
    let payload = serde_json::json!({
        "device_id": cfg.device_id,
        "cmd": cmd_parts[0],
        "args": args_json,
    });

    match api.create_terminal_session(&read_token, &payload).await {
        Ok(data) => match serde_json::from_slice::<serde_json::Value>(&data) {
            Ok(result) => println!(
                "{}",
                serde_json::to_string_pretty(&result).unwrap_or_default()
            ),
            Err(_) => println!("{}", String::from_utf8_lossy(&data)),
        },
        Err(e) => {
            eprintln!("Error creating terminal session: {}", e);
            std::process::exit(1);
        }
    }
}

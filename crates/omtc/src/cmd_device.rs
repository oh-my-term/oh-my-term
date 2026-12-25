//! `omtc device` — manage remote `omtc` peers, run one-shot commands, and operate on sessions:
//!   omtc device help [<subcommand>]
//!   omtc device add <alias> [tofu-yaml|file|-|host:port] [options] [--json]
//!   omtc device ls [<alias>] [--json]
//!   omtc device rm <alias> [--json]
//!   omtc device pubkey [--identity <path>] [--json]
//!   omtc device exec <alias> [--cwd <dir>] [-s|--session <name|id>] [--sh|-c] [--timeout <secs>] [--json] [--] <cmd> [args...]
//!   omtc device new <alias> [-n|--name <name>] [--cwd <dir>] [-a|--attach] [--json] [--] [<shell> [args...]]
//!   omtc device attach <alias> [<session_name|session_id>]
//!   omtc device run <alias> <session_name|session_id> [--sh|-c] [--timeout <secs>] [--json] [--] <cmd> [args...]
//!   omtc device close <alias> <session_name|session_id> [--json]

use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use omt_common::message::TerminalMessage;
use omt_common::models::{DerpServerSpec, TailscaleEndpoint, parse_derp_node_key};
use omt_common::proto::DEVICE_CONTROL_SID;
use omtc_lib::viewer_client::{
    AuthMode, ConnectedVia, PrivateKey, ViewerAuthError, ViewerClient, ViewerEvent,
    format_direct_ws_url, format_openssh_pubkey,
};
use serde::Deserialize;

use crate::cmd_attach::{
    EscapeAction, EscapeMachine, PickerKey, PickerScreen, id_prefix, raw_notice, read_picker_key,
    truncate_chars,
};
use crate::device_store::{
    SavedDevice, default_devices_path, get_device_at, list_devices_at, looks_like_tofu_yaml,
    now_unix_secs, parse_tofu_yaml, remove_device_at, update_last_address_at, upsert_device_at,
    validate_alias, validate_identity_sha256,
};
use crate::term_raw::{self, RawGuard};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const CATALOG_TIMEOUT: Duration = Duration::from_secs(15);
const CREATE_TIMEOUT: Duration = Duration::from_secs(15);

static JSON_OUTPUT: AtomicBool = AtomicBool::new(false);

fn set_json_output(enabled: bool) {
    JSON_OUTPUT.store(enabled, Ordering::Relaxed);
}

fn is_json_output() -> bool {
    JSON_OUTPUT.load(Ordering::Relaxed)
}

fn fail_exit(code: i32, msg: impl AsRef<str>) -> ! {
    let msg = msg.as_ref();
    if is_json_output() {
        println!("{}", serde_json::json!({ "ok": false, "error": msg }));
    } else {
        eprintln!("Error: {msg}");
    }
    std::process::exit(code);
}

pub(crate) const DEVICE_USAGE: &str = "\
Usage: omtc device <subcommand> [options]

Subcommands:
  exec    Run a one-shot command on a remote device (like `ssh <host> <cmd>`, no session created)
  ls      List configured remote devices, or list sessions on <alias>
  add     Register and trust a remote omtc device (paste `omtc tofu`, file, stdin, or host:port)
  rm      Remove a saved remote device alias
  pubkey  Print the local omtc OpenSSH public key (for remote ~/.ssh/authorized_keys)
  new     Create a persistent background PTY session on <alias> (prints session ID; add -a to attach)
  attach  Attach interactively to a live remote PTY session
  run     Run a command inheriting an existing session's live cwd & env (alias for `exec -s <session>`)
  close   Close/delete a remote session
  help    Show detailed help and examples for any subcommand (`omtc device help <subcommand>`)

All non-interactive subcommands support `--json` for structured machine-readable output.

Quick examples:
  omtc device exec mybox ls -la
  omtc device exec mybox --cwd ~/proj --json -- git status -s
  omtc device ls mybox --json
  omtc device new mybox -n dev -a
  omtc device help exec";

pub(crate) fn device_help_text(sub: Option<&str>) -> Option<&'static str> {
    match sub {
        None => Some(DEVICE_USAGE),
        Some("help") => Some("\
Usage: omtc device help [<subcommand>]

Show detailed usage, flags, JSON output format, and examples for `omtc device`
or a specific subcommand (exec, ls, add, rm, pubkey, new, attach, run, close)."),
        Some("exec") => Some("\
Usage: omtc device exec <alias> [options] [--] <cmd> [args...]

Run a one-shot command directly on a remote omtc device without creating a
persistent session (a direct replacement for `ssh <host> <cmd>`). Streams
stdout/stderr over E2E encryption, returns the remote exit code, and leaves
zero session state behind.

Options:
  --cwd <dir>              Working directory on the remote device (supports `~`; default: remote $HOME)
  -s, --session <name|id>  Optional: inherit an existing session's live cwd & environment
  --sh, -c                 Execute <cmd> through the remote shell (for pipes, &&, redirects, $VAR)
  --timeout <secs>         Abort remote command if it exceeds <secs> seconds
  --json                   Emit a single JSON result object on stdout (buffers stdout/stderr)
  --                       Separate omtc options from command flags (e.g. `-- ls -la`)

JSON output:
  {\"ok\":true,\"device\":\"...\",\"session_id\":null,\"cwd\":\"...\",\"cmd\":\"...\",\"args\":[...],\"shell\":false,\"exit_code\":0,\"stdout\":\"...\",\"stderr\":\"...\",\"timed_out\":false,\"cancelled\":false}

Examples:
  omtc device exec mbp ls -la
  omtc device exec mbp --cwd ~/work -- git status -s
  omtc device exec mbp -c \"df -h | head -5\"
  omtc device exec mbp --json -- uname -a
  omtc device exec mbp -s my-dev -- cargo test"),
        Some("run") => Some("\
Usage: omtc device run <alias> <session_name|session_id> [options] [--] <cmd> [args...]

Run a command asynchronously on <alias> inheriting the target session's live
working directory and environment without writing to or disturbing its PTY.
For commands that do not need an existing session, prefer `omtc device exec`.

Options:
  --cwd <dir>       Override working directory (relative to session cwd if not absolute)
  --sh, -c          Execute through the remote shell
  --timeout <secs>  Kill remote command after <secs> seconds
  --json            Emit a single JSON result object on stdout
  --                Separate omtc options from command flags

Examples:
  omtc device run mbp dev-shell -- git status
  omtc device run mbp dev-shell --json -c \"ls -la | wc -l\""),
        Some("new") => Some("\
Usage: omtc device new <alias> [options] [--] [<shell> [args...]]

Create a persistent PTY session on <alias>. By default it starts in the
background and prints the new session UUID (ideal for scripting). Pass `-a`
to attach interactively right away. For one-shot commands like `ssh host ls`,
use `omtc device exec` instead so no session is left behind.

Options:
  -n, --name <name>  Assign a human-readable session name
  --cwd <dir>        Initial working directory on the remote device
  -a, --attach       Attach interactively after creating the session (incompatible with --json)
  --json             Output {\"ok\":true,\"device\":\"...\",\"session_id\":\"...\",\"name\":\"...\",\"cmd\":\"...\",\"args\":[...],\"cwd\":\"...\"}
  --                 Separate omtc options from shell/command flags

Examples:
  omtc device new mbp -n work -a
  omtc device new mbp -n bg-shell --cwd ~/proj --json"),
        Some("ls") | Some("list") | Some("ps") => Some("\
Usage: omtc device ls [<alias>] [--json]

Without <alias>: list all locally saved remote device aliases.
With <alias>:    connect to <alias> and list all its remote sessions.

Options:
  --json  Output structured JSON (`{\"ok\":true,\"devices\":[...]}` or `{\"ok\":true,\"device\":\"...\",\"os\":\"...\",\"sessions\":[...]}`)

Examples:
  omtc device ls
  omtc device ls --json
  omtc device ls mbp --json"),
        Some("add") => Some("\
Usage: omtc device add <alias> [<tofu-yaml|file|-|host:port>] [options]

Register and trust a remote omtc device under <alias>. Accepts `omtc tofu`
YAML directly as an argument, via `--file`, on stdin (`-` / `--stdin`), or
explicit `--addr` / `--derp` options.

Options:
  --file <path>          Read `omtc tofu` YAML from file
  --stdin, -             Read `omtc tofu` YAML from stdin
  --addr <host:port>     Direct listener address (repeatable)
  --derp <url>           Tailscale DERP relay URL (with --node-key)
  --node-key <key>       Remote Tailscale DERP node key
  --ip-derp              Enable IP-pinned DERP mode
  --cert-sha256 <pin>    TLS certificate SHA-256 pin for DERP
  --sni <host>           TLS SNI hostname override
  --stun-port <port>     Custom STUN port
  --fingerprint <sha>    Pin remote device identity SHA256:...
  --tofu <16-hex>        Pin 16-hex TOFU bootstrap commit
  -n, --name <label>     Display label override
  --identity <path>      Custom local private key path
  --password             Prompt for remote device password to register pubkey
  --no-verify            Save without connecting/verifying first
  -f, --force            Overwrite existing alias
  --json                 Output structured JSON on success/failure

Examples:
  ssh mbp omtc tofu | omtc device add mbp -
  omtc device add mbp 192.168.1.10:4222 --fingerprint SHA256:... --json"),
        Some("rm") | Some("remove") => Some("\
Usage: omtc device rm <alias> [--json]

Remove a saved remote device alias from the local device store.

Options:
  --json  Output {\"ok\":true,\"alias\":\"...\",\"removed\":true}"),
        Some("pubkey") => Some("\
Usage: omtc device pubkey [--identity <path>] [--json]

Print the local omtc OpenSSH public key line to add to a remote host's
~/.ssh/authorized_keys.

Options:
  --identity <path>  Read/initialize identity key at a custom path
  --json             Output {\"ok\":true,\"pubkey\":\"ssh-...\"}"),
        Some("attach") => Some("\
Usage: omtc device attach <alias> [<session_name|session_id>]

Attach interactively to a live remote PTY session. If <session> is omitted or
matches multiple sessions on a TTY, opens an interactive picker. Detach at
any time with Ctrl+A then D.

Note: `attach` is interactive and does not support `--json`; use `exec --json`
or `run --json` for structured command output."),
        Some("close") => Some("\
Usage: omtc device close <alias> <session_name|session_id> [--json]

Close and remove a remote session on <alias> (sends immediate kill if a PTY
is running).

Options:
  --json  Output {\"ok\":true,\"device\":\"...\",\"session_id\":\"...\",\"name\":\"...\",\"closed\":true}

Examples:
  omtc device close mbp de8c0772
  omtc device close mbp work --json"),
        Some(_) => None,
    }
}

fn cmd_device_help(args: &[String]) {
    let sub = args.first().map(String::as_str);
    match device_help_text(sub) {
        Some(text) => println!("{text}"),
        None => {
            let unknown = sub.unwrap_or("");
            eprintln!("Unknown device subcommand '{unknown}'.\n\n{DEVICE_USAGE}");
            std::process::exit(2);
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct RemoteSession {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub cmd: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub session_kind: Option<String>,
    #[serde(default)]
    pub updated_ms: u64,
}

impl RemoteSession {
    pub(crate) fn is_live(&self) -> bool {
        matches!(self.status.as_str(), "running" | "starting")
    }

    pub(crate) fn is_acp(&self) -> bool {
        self.session_kind.as_deref() == Some("acp")
    }

    pub(crate) fn display_label(&self) -> &str {
        if !self.name.is_empty() {
            &self.name
        } else if !self.cmd.is_empty() {
            &self.cmd
        } else {
            "session"
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SessionMatch {
    Single(String),
    Ambiguous {
        reason: String,
        candidates: Vec<String>,
    },
    NotFound(String),
}

pub(crate) async fn cmd_device(args: &[String]) {
    set_json_output(false);
    let Some(sub) = args.first().map(String::as_str) else {
        eprintln!("{DEVICE_USAGE}");
        std::process::exit(1);
    };
    let rest = &args[1..];
    if matches!(sub, "-h" | "--help") {
        println!("{DEVICE_USAGE}");
        return;
    }
    if sub == "help" {
        cmd_device_help(rest);
        return;
    }
    match sub {
        "add" => cmd_device_add(rest).await,
        "ls" | "list" | "ps" => cmd_device_ls(rest).await,
        "rm" | "remove" => cmd_device_rm(rest),
        "pubkey" => cmd_device_pubkey(rest),
        "exec" => cmd_device_exec(rest).await,
        "new" => cmd_device_new(rest).await,
        "attach" => cmd_device_attach(rest).await,
        "run" => cmd_device_run(rest).await,
        "close" => cmd_device_close(rest).await,
        other => {
            eprintln!("unknown device subcommand: {other}\n\n{DEVICE_USAGE}");
            std::process::exit(2);
        }
    }
}

// ---------------------------------------------------------------------------
// omtc device pubkey
// ---------------------------------------------------------------------------

fn cmd_device_pubkey(args: &[String]) {
    let mut identity_path: Option<PathBuf> = None;
    let mut json_out = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--identity" => {
                let Some(val) = args.get(i + 1) else {
                    fail_exit(2, "--identity requires a path");
                };
                identity_path = Some(PathBuf::from(val));
                i += 2;
            }
            "--json" => {
                json_out = true;
                set_json_output(true);
                i += 1;
            }
            "-h" | "--help" => {
                println!("{}", device_help_text(Some("pubkey")).unwrap());
                return;
            }
            other => {
                fail_exit(2, format!("unknown argument: {other}"));
            }
        }
    }
    let key = load_client_identity(identity_path.as_deref());
    match format_openssh_pubkey(&key) {
        Ok(line) => {
            if json_out {
                println!("{}", serde_json::json!({ "ok": true, "pubkey": line }));
            } else {
                println!("{line}");
            }
        }
        Err(e) => fail_exit(1, e),
    }
}

// ---------------------------------------------------------------------------
// omtc device rm
// ---------------------------------------------------------------------------

fn cmd_device_rm(args: &[String]) {
    let mut alias: Option<String> = None;
    let mut json_out = false;
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{}", device_help_text(Some("rm")).unwrap());
                return;
            }
            "--json" => {
                json_out = true;
                set_json_output(true);
            }
            other if other.starts_with('-') => {
                fail_exit(2, format!("unknown option '{other}'"));
            }
            other => {
                if alias.is_some() {
                    fail_exit(2, "Usage: omtc device rm <alias> [--json]");
                }
                alias = Some(other.to_string());
            }
        }
    }
    let Some(alias) = alias else {
        fail_exit(2, "Usage: omtc device rm <alias> [--json]");
    };
    let path = default_devices_path();
    match remove_device_at(&path, &alias) {
        Ok(true) => {
            if json_out {
                println!(
                    "{}",
                    serde_json::json!({ "ok": true, "alias": alias, "removed": true })
                );
            } else {
                println!("removed device '{alias}'");
            }
        }
        Ok(false) => {
            if json_out {
                println!(
                    "{}",
                    serde_json::json!({
                        "ok": false,
                        "alias": alias,
                        "removed": false,
                        "error": format!("device alias '{alias}' not found")
                    })
                );
            } else {
                eprintln!("device alias '{alias}' not found");
            }
            std::process::exit(1);
        }
        Err(e) => fail_exit(1, e),
    }
}

// ---------------------------------------------------------------------------
// omtc device add
// ---------------------------------------------------------------------------

async fn cmd_device_add(args: &[String]) {
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help") {
        println!("{}", device_help_text(Some("add")).unwrap());
        std::process::exit(if args.is_empty() { 2 } else { 0 });
    }
    if args.iter().any(|a| a == "--json") {
        set_json_output(true);
    }
    let alias = args[0].clone();
    if let Err(e) = validate_alias(&alias) {
        fail_exit(2, format!("invalid alias '{alias}': {e}"));
    }

    let mut file_path: Option<PathBuf> = None;
    let mut from_stdin = false;
    let mut positional: Option<String> = None;
    let mut cli_addrs: Vec<String> = Vec::new();
    let mut derp_urls: Vec<String> = Vec::new();
    let mut derp_node_key: Option<String> = None;
    let mut derp_ip_mode = false;
    let mut derp_cert_pin: Option<String> = None;
    let mut derp_sni: Option<String> = None;
    let mut derp_stun_port: Option<u16> = None;
    let mut cli_fp: Option<String> = None;
    let mut cli_tofu: Option<String> = None;
    let mut cli_name: Option<String> = None;
    let mut identity_path: Option<PathBuf> = None;
    let mut use_password = false;
    let mut no_verify = false;
    let mut force = false;
    let mut json_out = false;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--file" => {
                let Some(v) = args.get(i + 1) else {
                    eprintln!("Error: --file requires a path");
                    std::process::exit(2);
                };
                file_path = Some(PathBuf::from(v));
                i += 2;
            }
            "--stdin" => {
                from_stdin = true;
                i += 1;
            }
            "--addr" | "--address" => {
                let Some(v) = args.get(i + 1) else {
                    eprintln!("Error: --addr requires host:port");
                    std::process::exit(2);
                };
                cli_addrs.push(v.clone());
                i += 2;
            }
            "--derp" => {
                let Some(v) = args.get(i + 1) else {
                    eprintln!("Error: --derp requires a URL");
                    std::process::exit(2);
                };
                derp_urls.push(v.clone());
                i += 2;
            }
            "--node-key" => {
                let Some(v) = args.get(i + 1) else {
                    eprintln!("Error: --node-key requires a DERP node_key");
                    std::process::exit(2);
                };
                derp_node_key = Some(v.clone());
                i += 2;
            }
            "--ip-derp" => {
                derp_ip_mode = true;
                i += 1;
            }
            "--cert-sha256" => {
                let Some(v) = args.get(i + 1) else {
                    eprintln!("Error: --cert-sha256 requires a pin");
                    std::process::exit(2);
                };
                derp_cert_pin = Some(v.clone());
                i += 2;
            }
            "--sni" => {
                let Some(v) = args.get(i + 1) else {
                    eprintln!("Error: --sni requires a hostname");
                    std::process::exit(2);
                };
                derp_sni = Some(v.clone());
                i += 2;
            }
            "--stun-port" => {
                let Some(v) = args.get(i + 1) else {
                    eprintln!("Error: --stun-port requires a port number");
                    std::process::exit(2);
                };
                derp_stun_port = Some(v.parse::<u16>().unwrap_or_else(|_| {
                    eprintln!("Error: invalid --stun-port '{v}'");
                    std::process::exit(2);
                }));
                i += 2;
            }
            "--fingerprint" | "--identity-sha256" => {
                let Some(v) = args.get(i + 1) else {
                    eprintln!("Error: --fingerprint requires SHA256:...");
                    std::process::exit(2);
                };
                cli_fp = Some(v.clone());
                i += 2;
            }
            "--tofu" | "--tofu-fingerprint" => {
                let Some(v) = args.get(i + 1) else {
                    eprintln!("Error: --tofu requires 16-hex bootstrap commit");
                    std::process::exit(2);
                };
                cli_tofu = Some(v.clone());
                i += 2;
            }
            "--name" | "-n" => {
                let Some(v) = args.get(i + 1) else {
                    eprintln!("Error: --name requires a value");
                    std::process::exit(2);
                };
                cli_name = Some(v.clone());
                i += 2;
            }
            "--identity" => {
                let Some(v) = args.get(i + 1) else {
                    eprintln!("Error: --identity requires a path");
                    std::process::exit(2);
                };
                identity_path = Some(PathBuf::from(v));
                i += 2;
            }
            "--password" => {
                use_password = true;
                i += 1;
            }
            "--no-verify" => {
                no_verify = true;
                i += 1;
            }
            "-f" | "--force" => {
                force = true;
                i += 1;
            }
            "--json" => {
                json_out = true;
                set_json_output(true);
                i += 1;
            }
            "-h" | "--help" => {
                println!("{}", device_help_text(Some("add")).unwrap());
                return;
            }
            "-" => {
                from_stdin = true;
                i += 1;
            }
            other if other.starts_with('-') => {
                eprintln!("Error: unknown option '{other}'");
                std::process::exit(2);
            }
            other => {
                if positional.is_some() {
                    eprintln!("Error: unexpected extra argument '{other}'");
                    std::process::exit(2);
                }
                positional = Some(other.to_string());
                i += 1;
            }
        }
    }

    // Resolve `omtc tofu` YAML input from:
    // 1. --file <path>
    // 2. --stdin / `-`
    // 3. positional argument (YAML text, readable file path, or host:port address)
    // 4. piped stdin or interactive paste when no --addr/--derp given
    let mut yaml_text: Option<String> = None;
    if let Some(ref path) = file_path {
        let text = std::fs::read_to_string(path).unwrap_or_else(|e| {
            eprintln!("Error reading {}: {e}", path.display());
            std::process::exit(1);
        });
        yaml_text = Some(text);
    } else if from_stdin {
        yaml_text = Some(read_all_stdin_or_exit());
    } else if let Some(ref pos) = positional {
        if looks_like_tofu_yaml(pos) {
            yaml_text = Some(pos.clone());
        } else if Path::new(pos).is_file() {
            let text = std::fs::read_to_string(pos).unwrap_or_else(|e| {
                eprintln!("Error reading {pos}: {e}");
                std::process::exit(1);
            });
            yaml_text = Some(text);
        } else {
            cli_addrs.push(pos.clone());
        }
    } else if cli_addrs.is_empty() && derp_urls.is_empty() {
        if !std::io::stdin().is_terminal() {
            yaml_text = Some(read_all_stdin_or_exit());
        } else {
            eprintln!("Paste `omtc tofu` YAML output below, then press Ctrl+D:");
            yaml_text = Some(read_all_stdin_or_exit());
        }
    }

    let mut name: Option<String> = None;
    let mut addresses: Vec<String> = Vec::new();
    let mut tailscale: Option<TailscaleEndpoint> = None;
    let mut tofu_fingerprint: Option<String> = None;
    let mut identity_sha256: Option<String> = None;

    if let Some(raw_yaml) = yaml_text {
        let parsed = parse_tofu_yaml(&raw_yaml).unwrap_or_else(|e| {
            eprintln!("Error parsing omtc tofu YAML: {e}");
            std::process::exit(1);
        });
        name = parsed.name;
        addresses = parsed.addresses;
        tailscale = parsed.tailscale;
        tofu_fingerprint = parsed.tofu_fingerprint;
        identity_sha256 = parsed.identity_sha256;
    }

    for addr in cli_addrs {
        if let Err(e) = format_direct_ws_url(&addr) {
            eprintln!("Error: {e}");
            std::process::exit(2);
        }
        if !addresses.contains(&addr) {
            addresses.push(addr);
        }
    }

    if !derp_urls.is_empty() {
        let Some(node_key) = derp_node_key else {
            eprintln!("Error: --derp requires --node-key <nodekey:...>");
            std::process::exit(2);
        };
        if let Err(e) = parse_derp_node_key(&node_key) {
            eprintln!("Error: {e}");
            std::process::exit(2);
        }
        let mut servers = Vec::new();
        for url in derp_urls {
            let spec = DerpServerSpec {
                url,
                name: None,
                ip_derp: derp_ip_mode,
                cert_sha256: derp_cert_pin.clone(),
                sni: derp_sni.clone(),
                host_header: None,
                cert_name: None,
                ipv4: None,
                ipv6: None,
                stun_port: derp_stun_port,
            };
            if let Err(e) = spec.validate() {
                eprintln!("Error: invalid DERP server: {e}");
                std::process::exit(2);
            }
            servers.push(spec);
        }
        tailscale = Some(TailscaleEndpoint {
            node_key,
            derp_servers: servers,
            tailscale_ip: None,
        });
    }

    if let Some(n) = cli_name {
        name = Some(n);
    }
    if let Some(fp) = cli_fp {
        identity_sha256 = Some(validate_identity_sha256(&fp).unwrap_or_else(|e| {
            eprintln!("Error: {e}");
            std::process::exit(2);
        }));
    }
    if let Some(tf) = cli_tofu {
        if let Err(e) = omtc_lib::bootstrap_commit::parse_bootstrap_commit(&tf) {
            eprintln!("Error: {e}");
            std::process::exit(2);
        }
        tofu_fingerprint = Some(tf.trim().to_ascii_lowercase());
    }

    if addresses.is_empty() && tailscale.is_none() {
        eprintln!("Error: provide `omtc tofu` output, --addr <host:port>, or --derp <url> --node-key <key>");
        std::process::exit(2);
    }

    let store_path = default_devices_path();
    if !force
        && get_device_at(&store_path, &alias)
            .unwrap_or_else(|e| {
                eprintln!("Error reading devices store: {e}");
                std::process::exit(1);
            })
            .is_some()
    {
        eprintln!("Error: device alias '{alias}' already exists (use --force to overwrite)");
        std::process::exit(1);
    }

    let mut device = SavedDevice {
        alias: alias.clone(),
        name,
        addresses,
        tailscale,
        identity_sha256: identity_sha256.clone().unwrap_or_default(),
        tofu_fingerprint,
        identity_path: identity_path.as_ref().map(|p| p.display().to_string()),
        last_address: None,
        added_at: now_unix_secs(),
    };

    if no_verify {
        if device.identity_sha256.is_empty() {
            eprintln!("Error: --no-verify requires identity_sha256 (from `omtc tofu` or --fingerprint)");
            std::process::exit(2);
        }
        if let Err(e) = upsert_device_at(&store_path, device.clone(), force) {
            eprintln!("Error: {e}");
            std::process::exit(1);
        }
        println!(
            "added device '{}' ({}) [unverified]",
            device.alias,
            device.summary_endpoint()
        );
        return;
    }

    let client_key = load_client_identity(identity_path.as_deref());
    let trust = device.trust().unwrap_or_else(|e| {
        eprintln!("Error: {e}");
        std::process::exit(1);
    });
    let has_pre_pin = trust.expected_sha256.is_some() || trust.expected_tofu_commit.is_some();

    eprintln!("connecting to '{}' ({})...", alias, device.summary_endpoint());
    let mut client = connect_with_error(&device).await;
    if let ConnectedVia::Direct(ref addr) = *client.via() {
        device.last_address = Some(addr.clone());
    }

    let auth_mode = if use_password {
        let pw = prompt_password(&alias);
        AuthMode::Password {
            password: pw,
            register_key: true,
        }
    } else {
        AuthMode::AuthorizedKeys
    };

    let outcome = match client
        .authenticate_sid(DEVICE_CONTROL_SID, &client_key, &auth_mode, &trust)
        .await
    {
        Ok(out) => out,
        Err(ViewerAuthError::Unauthorized(reason)) if !use_password => {
            eprintln!("remote device rejected this omtc's public key: {reason}");
            if let Ok(pub_line) = format_openssh_pubkey(&client_key) {
                eprintln!("\nOption 1: add this public key to remote ~/.ssh/authorized_keys:");
                eprintln!("  {pub_line}");
            }
            if term_raw::is_tty() {
                eprintln!("\nOption 2: authenticate once with the remote device's `omtc passwd` to auto-register this key.");
                if prompt_yes_no("Authenticate with remote device password now? [y/N]: ") {
                    client.close().await;
                    let pw = prompt_password(&alias);
                    client = connect_with_error(&device).await;
                    if let ConnectedVia::Direct(ref addr) = *client.via() {
                        device.last_address = Some(addr.clone());
                    }
                    match client
                        .authenticate_sid(
                            DEVICE_CONTROL_SID,
                            &client_key,
                            &AuthMode::Password {
                                password: pw,
                                register_key: true,
                            },
                            &trust,
                        )
                        .await
                    {
                        Ok(out) => {
                            eprintln!("password verified and public key registered on remote device");
                            out
                        }
                        Err(e) => {
                            eprintln!("Error: {e}");
                            std::process::exit(1);
                        }
                    }
                } else {
                    std::process::exit(1);
                }
            } else {
                eprintln!("Hint: add the key above on the remote device or re-run with --password on a TTY.");
                std::process::exit(1);
            }
        }
        Err(e) => {
            eprintln!("Error: {e}");
            std::process::exit(1);
        }
    };

    if !has_pre_pin {
        if !term_raw::is_tty() {
            eprintln!(
                "Error: refusing to trust unpinned remote identity '{}' in non-interactive mode; pass `omtc tofu` output, --fingerprint, or --tofu",
                outcome.device_sha256
            );
            std::process::exit(1);
        }
        eprintln!("Remote device identity: {}", outcome.device_sha256);
        if !prompt_yes_no("Trust and pin this device identity? [y/N]: ") {
            eprintln!("aborted");
            std::process::exit(1);
        }
    }

    device.identity_sha256 = outcome.device_sha256.clone();

    // Fetch remote device name if not already populated.
    if device.name.is_none()
        && let Ok(reply) = client
            .catalog_request(&serde_json::json!({"op": "list", "after": ""}), CATALOG_TIMEOUT)
            .await
        && let Some(dn) = reply.get("device_name").and_then(|v| v.as_str())
        && !dn.trim().is_empty()
    {
        device.name = Some(dn.trim().to_string());
    }
    let via_desc = format_via(client.via());
    client.close().await;

    if let Err(e) = upsert_device_at(&store_path, device.clone(), force) {
        fail_exit(1, format!("saving device: {e}"));
    }

    if json_out {
        println!(
            "{}",
            serde_json::json!({
                "ok": true,
                "alias": device.alias,
                "name": device.name,
                "via": via_desc,
                "endpoint": device.summary_endpoint(),
                "addresses": device.addresses,
                "identity_sha256": device.identity_sha256,
            })
        );
    } else {
        println!(
            "added device '{}' ({}) via {} — identity {}",
            device.alias,
            device.name.as_deref().unwrap_or(&device.alias),
            via_desc,
            device.identity_sha256
        );
    }
}

// ---------------------------------------------------------------------------
// omtc device ls [<alias>] [--json]
// ---------------------------------------------------------------------------

async fn cmd_device_ls(args: &[String]) {
    let mut alias: Option<String> = None;
    let mut json_out = false;
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{}", device_help_text(Some("ls")).unwrap());
                return;
            }
            "--json" => {
                json_out = true;
                set_json_output(true);
            }
            other if other.starts_with('-') => {
                fail_exit(2, format!("unknown option '{other}'"));
            }
            other => {
                if alias.is_some() {
                    fail_exit(2, "Usage: omtc device ls [<alias>] [--json]");
                }
                alias = Some(other.to_string());
            }
        }
    }
    let Some(alias) = alias else {
        let devices = list_devices_at(&default_devices_path()).unwrap_or_else(|e| fail_exit(1, e));
        if json_out {
            let items: Vec<serde_json::Value> = devices
                .iter()
                .map(|d| {
                    serde_json::json!({
                        "alias": d.alias,
                        "name": d.name,
                        "endpoint": d.summary_endpoint(),
                        "addresses": d.addresses,
                        "last_address": d.last_address,
                        "identity_sha256": d.identity_sha256,
                        "tofu_fingerprint": d.tofu_fingerprint,
                    })
                })
                .collect();
            println!("{}", serde_json::json!({ "ok": true, "devices": items }));
            return;
        }
        if devices.is_empty() {
            println!("no remote devices configured (run `omtc device add <alias>` to add one)");
            return;
        }
        println!(
            "{:<16}  {:<18}  {:<28}  {}",
            "ALIAS", "NAME", "ENDPOINT", "IDENTITY"
        );
        for d in &devices {
            println!(
                "{:<16}  {:<18}  {:<28}  {}",
                truncate_chars(&d.alias, 16),
                truncate_chars(d.name.as_deref().unwrap_or("-"), 18),
                truncate_chars(&d.summary_endpoint(), 28),
                truncate_chars(&d.identity_sha256, 24)
            );
        }
        return;
    };
    let (device, mut client, _) = connect_authenticated_device(&alias).await;
    let (sessions, remote_os) = fetch_all_remote_sessions(&mut client).await;
    client.close().await;
    if json_out {
        let items: Vec<serde_json::Value> = sorted_remote_sessions(&sessions)
            .into_iter()
            .map(|s| {
                serde_json::json!({
                    "id": s.id,
                    "name": s.name,
                    "cmd": s.cmd,
                    "status": s.status,
                    "cwd": s.cwd,
                    "session_kind": s.session_kind,
                    "updated_ms": s.updated_ms,
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::json!({
                "ok": true,
                "device": device.alias,
                "os": remote_os,
                "sessions": items,
            })
        );
        return;
    }
    print_remote_session_table(&device.alias, &sessions);
}

fn print_remote_session_table(alias: &str, sessions: &[RemoteSession]) {
    if sessions.is_empty() {
        println!("no sessions on device '{alias}'");
        return;
    }
    println!("{:<8}  {:<8}  {:<24}  {}", "ID", "STATUS", "NAME", "CMD / CWD");
    for s in sorted_remote_sessions(sessions) {
        let info = match (&s.cmd, &s.cwd) {
            (c, Some(d)) if !c.is_empty() && !d.is_empty() => format!("{c} ({d})"),
            (c, _) if !c.is_empty() => c.clone(),
            (_, Some(d)) if !d.is_empty() => d.clone(),
            _ => "-".to_string(),
        };
        println!(
            "{:<8}  {:<8}  {:<24}  {}",
            id_prefix(&s.id),
            truncate_chars(&s.status, 8),
            truncate_chars(s.display_label(), 24),
            truncate_chars(&info, 48)
        );
    }
}

// ---------------------------------------------------------------------------
// omtc device new <alias> [-n <name>] [--cwd <dir>] [-a|--attach] [--] [<shell> [args...]]
// ---------------------------------------------------------------------------

async fn cmd_device_new(args: &[String]) {
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help") {
        println!("{}", device_help_text(Some("new")).unwrap());
        std::process::exit(if args.is_empty() { 2 } else { 0 });
    }
    let alias = &args[0];
    let mut session_name = String::new();
    let mut cwd = String::new();
    let mut attach_after = false;
    let mut json_out = false;
    let mut cmd_parts: Vec<String> = Vec::new();

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "-n" | "--name" => {
                let Some(v) = args.get(i + 1) else {
                    fail_exit(2, "--name requires a value");
                };
                session_name = v.clone();
                i += 2;
            }
            "--cwd" => {
                let Some(v) = args.get(i + 1) else {
                    fail_exit(2, "--cwd requires a directory");
                };
                cwd = v.clone();
                i += 2;
            }
            "-a" | "--attach" => {
                attach_after = true;
                i += 1;
            }
            "--json" => {
                json_out = true;
                set_json_output(true);
                i += 1;
            }
            "--" => {
                cmd_parts.extend_from_slice(&args[i + 1..]);
                break;
            }
            "-h" | "--help" => {
                println!("{}", device_help_text(Some("new")).unwrap());
                return;
            }
            other if other.starts_with('-') => {
                fail_exit(2, format!("unknown option '{other}' (use `--` before command flags)"));
            }
            _ => {
                cmd_parts.extend_from_slice(&args[i..]);
                break;
            }
        }
    }
    if attach_after && json_out {
        fail_exit(2, "--attach cannot be combined with --json");
    }

    let (device, mut client, client_key) = connect_authenticated_device(alias).await;
    let trust = device.trust().unwrap_or_else(|e| {
        eprintln!("Error: {e}");
        std::process::exit(1);
    });

    // Discover remote OS to pick a sensible default shell when omitted.
    let (_sessions, remote_os) = fetch_all_remote_sessions(&mut client).await;
    let (cmd, cmd_args) = if cmd_parts.is_empty() {
        (default_shell_for_os(remote_os.as_deref()).to_string(), Vec::new())
    } else {
        (cmd_parts[0].clone(), cmd_parts[1..].to_vec())
    };

    let sid = generate_uuid_v4();
    let reserve_payload = serde_json::json!({
        "op": "reserve",
        "id": sid,
        "name": session_name,
        "group_name": "",
        "cwd": (!cwd.is_empty()).then_some(&cwd),
    });
    if let Err(e) = client.catalog_request(&reserve_payload, CATALOG_TIMEOUT).await {
        eprintln!("Error reserving remote session: {e}");
        std::process::exit(1);
    }

    let (cols, rows) = term_raw::terminal_size().unwrap_or((80, 24));
    match client
        .create_session(
            &sid,
            &client_key,
            &trust,
            &cmd,
            &cmd_args,
            &cwd,
            &session_name,
            cols,
            rows,
            CREATE_TIMEOUT,
        )
        .await
    {
        Ok(true) => {}
        Ok(false) => {
            eprintln!("Error: remote session id collision (not freshly spawned)");
            std::process::exit(1);
        }
        Err(e) => {
            eprintln!("Error creating remote session: {e}");
            std::process::exit(1);
        }
    }

    if attach_after {
        let label = if !session_name.is_empty() {
            session_name
        } else {
            cmd
        };
        run_remote_attach_loop(client, &device.alias, &sid, &label).await;
    } else {
        client.close().await;
        if json_out {
            println!(
                "{}",
                serde_json::json!({
                    "ok": true,
                    "device": device.alias,
                    "session_id": sid,
                    "name": if session_name.is_empty() { None } else { Some(&session_name) },
                    "cmd": cmd,
                    "args": cmd_args,
                    "cwd": if cwd.is_empty() { None } else { Some(&cwd) },
                })
            );
        } else {
            println!("{sid}");
        }
    }
}

// ---------------------------------------------------------------------------
// omtc device attach <alias> [<session_name|session_id>]
// ---------------------------------------------------------------------------

async fn cmd_device_attach(args: &[String]) {
    if args.iter().any(|a| a == "--json") {
        set_json_output(true);
        fail_exit(
            2,
            "attach is interactive and does not support --json; use `omtc device exec --json` or `omtc device run --json`",
        );
    }
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help") || args.len() > 2 {
        println!("{}", device_help_text(Some("attach")).unwrap());
        std::process::exit(if args.first().is_some_and(|a| a == "-h" || a == "--help") {
            0
        } else {
            2
        });
    }
    let alias = &args[0];
    let target = args.get(1).map(String::as_str);

    let (device, mut client, client_key) = connect_authenticated_device(alias).await;
    let trust = device.trust().unwrap_or_else(|e| {
        eprintln!("Error: {e}");
        std::process::exit(1);
    });
    let (sessions, _) = fetch_all_remote_sessions(&mut client).await;
    let attachable: Vec<RemoteSession> = sessions
        .into_iter()
        .filter(|s| s.is_live() && !s.is_acp())
        .collect();

    let chosen = match select_remote_session(&device.alias, &attachable, target, "attach").await {
        Some(s) => s,
        None => {
            client.close().await;
            return;
        }
    };

    if let Err(e) = client
        .authenticate_sid(&chosen.id, &client_key, &AuthMode::AuthorizedKeys, &trust)
        .await
    {
        eprintln!("Error authenticating session {}: {e}", id_prefix(&chosen.id));
        client.close().await;
        std::process::exit(1);
    }

    run_remote_attach_loop(client, &device.alias, &chosen.id, chosen.display_label()).await;
}

async fn run_remote_attach_loop(
    client: ViewerClient,
    alias: &str,
    session_id: &str,
    label: &str,
) {
    let tty = term_raw::is_tty();
    let id8 = id_prefix(session_id);

    if tty {
        eprintln!(
            "[omtc] attaching to {alias}:{label} ({id8}) — detach: Ctrl+A D (or Ctrl+A Ctrl+D) · literal Ctrl+A: Ctrl+A A · help: Ctrl+A ?"
        );
    }

    let _guard = if tty {
        RawGuard::enter()
    } else {
        Ok(RawGuard::disabled())
    };
    if let Err(e) = &_guard {
        eprintln!("[omtc] warning: raw mode unavailable ({e}); continuing degraded");
    } else if tty {
        term_raw::set_window_title(&format!("omt: {alias}:{label} [{id8}]"));
    }

    let (sender, mut receiver) = client.into_split();

    // Send initial terminal geometry (if TTY) and request snapshot.
    if tty && let Some((cols, rows)) = term_raw::terminal_size() {
        let _ = sender
            .send_msg(&TerminalMessage {
                msg_type: "resize".into(),
                session_id: session_id.to_string(),
                cols: i32::from(cols),
                rows: i32::from(rows),
                ..Default::default()
            })
            .await;
    }
    if let Err(e) = sender
        .send_msg(&TerminalMessage {
            msg_type: "refresh".into(),
            session_id: session_id.to_string(),
            max_bytes: 0,
            ..Default::default()
        })
        .await
    {
        drop(_guard);
        eprintln!("[omtc] requesting remote snapshot failed: {e}");
        std::process::exit(2);
    }

    #[derive(Clone, Copy)]
    enum Outcome {
        Detached,
        Exited(i32),
    }

    let detach = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicBool::new(false));
    let write_failed = Arc::new(AtomicBool::new(false));
    let input_failed = Arc::new(AtomicBool::new(false));
    let notify = Arc::new(tokio::sync::Notify::new());

    // Stdin pump -> encrypted TypeInput
    let stdin_sender = sender.clone();
    let stdin_sid = session_id.to_string();
    let stdin_detach = detach.clone();
    let stdin_input_failed = input_failed.clone();
    let stdin_notify = notify.clone();
    let stdin_task = tokio::spawn(async move {
        use tokio::io::AsyncReadExt;
        let mut stdin = tokio::io::stdin();
        let mut buf = vec![0u8; 4096];
        let mut machine = EscapeMachine::new();
        loop {
            match stdin.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let mut to_send = Vec::with_capacity(n);
                    let mut wants_detach = false;
                    for &b in &buf[..n] {
                        match machine.feed(b) {
                            Some(EscapeAction::Forward(x)) => to_send.push(x),
                            Some(EscapeAction::ForwardBoth(x, y)) => {
                                to_send.push(x);
                                to_send.push(y);
                            }
                            Some(EscapeAction::Detach) => wants_detach = true,
                            Some(EscapeAction::ShowHelp) => {
                                raw_notice("Ctrl+A D detach · Ctrl+A A send Ctrl+A · Ctrl+A ? help");
                            }
                            None => {}
                        }
                    }
                    if !to_send.is_empty()
                        && stdin_sender.send_raw_input(&stdin_sid, &to_send).await.is_err()
                    {
                        stdin_input_failed.store(true, Ordering::Release);
                        stdin_notify.notify_one();
                        break;
                    }
                    if wants_detach {
                        stdin_detach.store(true, Ordering::Release);
                        stdin_notify.notify_one();
                        break;
                    }
                }
            }
        }
    });

    // Resize watcher (Unix SIGWINCH)
    #[cfg(unix)]
    let resize_task = if tty {
        let r_sender = sender.clone();
        let r_sid = session_id.to_string();
        Some(tokio::spawn(async move {
            let Ok(mut sig) =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::window_change())
            else {
                return;
            };
            while sig.recv().await.is_some() {
                if let Some((cols, rows)) = term_raw::terminal_size() {
                    let _ = r_sender
                        .send_msg(&TerminalMessage {
                            msg_type: "resize".into(),
                            session_id: r_sid.clone(),
                            cols: i32::from(cols),
                            rows: i32::from(rows),
                            ..Default::default()
                        })
                        .await;
                }
            }
        }))
    } else {
        None
    };

    // Snapshot buffering: buffer live output until snapshot_begin + snapshot chunks arrive (or 3s watchdog).
    let snapshot_pending = Arc::new(AtomicBool::new(true));
    let buffered: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
    let wd_pending = snapshot_pending.clone();
    let wd_buf = buffered.clone();
    let wd_done = done.clone();
    let wd_wf = write_failed.clone();
    let wd_notify = notify.clone();
    let watchdog = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(3)).await;
        if wd_done.load(Ordering::Acquire) {
            return;
        }
        let mut buf = wd_buf.lock().unwrap();
        if !wd_pending.swap(false, Ordering::AcqRel) {
            return;
        }
        let drained = std::mem::take(&mut *buf);
        drop(buf);
        if !drained.is_empty() && write_stdout_bytes(&drained).is_err() {
            wd_wf.store(true, Ordering::Release);
            wd_notify.notify_one();
        }
    });

    let mut in_snapshot = false;
    let outcome: Result<Outcome, String> = loop {
        tokio::select! {
            _ = notify.notified() => {
                if detach.load(Ordering::Acquire) {
                    break Ok(Outcome::Detached);
                }
                if write_failed.load(Ordering::Acquire) {
                    break Err("stdout closed".into());
                }
                if input_failed.load(Ordering::Acquire) {
                    break Err("lost connection to remote device while sending input".into());
                }
            }
            ev = receiver.recv_event() => {
                match ev {
                    Ok(None) => break Err("remote device closed connection".into()),
                    Err(e) => break Err(format!("remote connection error: {e}")),
                    Ok(Some(ViewerEvent::SnapshotBegin { sid, .. })) if sid == session_id => {
                        in_snapshot = true;
                        let mut buf = buffered.lock().unwrap();
                        buf.clear();
                        snapshot_pending.store(false, Ordering::Release);
                    }
                    Ok(Some(ViewerEvent::Output { sid, status, data })) if sid == session_id => {
                        if matches!(status.as_str(), "activity_active" | "activity_idle") && data.is_empty() {
                            continue;
                        }
                        if status == "snapshot" {
                            snapshot_pending.store(false, Ordering::Release);
                            if !data.is_empty() && write_stdout_bytes(&data).is_err() {
                                break Err("stdout closed".into());
                            }
                        } else {
                            let mut buf = buffered.lock().unwrap();
                            if snapshot_pending.load(Ordering::Acquire) && !in_snapshot {
                                buf.extend_from_slice(&data);
                            } else {
                                drop(buf);
                                in_snapshot = false;
                                if !data.is_empty() && write_stdout_bytes(&data).is_err() {
                                    break Err("stdout closed".into());
                                }
                            }
                        }
                    }
                    Ok(Some(ViewerEvent::Resize { sid, sender_id: 0, .. })) if sid == session_id => {
                        in_snapshot = false;
                    }
                    Ok(Some(ViewerEvent::ViewerStatus { sid, status, exit_code })) if sid == session_id => {
                        if matches!(status.as_str(), "exited" | "error") {
                            let drained = std::mem::take(&mut *buffered.lock().unwrap());
                            let _ = write_stdout_bytes(&drained);
                            break Ok(Outcome::Exited(exit_code));
                        }
                    }
                    Ok(Some(ViewerEvent::Error { sid, data, status, .. })) if sid == session_id => {
                        let msg = if !data.is_empty() { data } else { status };
                        break Err(format!("remote error: {msg}"));
                    }
                    _ => {}
                }
            }
        }
    };

    done.store(true, Ordering::Release);
    stdin_task.abort();
    watchdog.abort();
    #[cfg(unix)]
    if let Some(t) = resize_task {
        t.abort();
    }
    sender.close().await;
    drop(_guard);

    match outcome {
        Ok(Outcome::Detached) => {
            eprintln!("[detached]");
            if tty {
                eprintln!("reattach: omtc device attach {alias} {id8}");
            }
        }
        Ok(Outcome::Exited(code)) => {
            eprintln!("[omtc] remote session exited (code {code})");
            std::process::exit(normalize_exit_code(code));
        }
        Err(e) => {
            eprintln!("[omtc] {e}");
            std::process::exit(2);
        }
    }
}

// ---------------------------------------------------------------------------
// omtc device exec <alias> [--cwd <dir>] [-s <session>] [--sh|-c] [--timeout <secs>] [--json] [--] <cmd> [args...]
// omtc device run <alias> <session> [--cwd <dir>] [--sh|-c] [--timeout <secs>] [--json] [--] <cmd> [args...]
// ---------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
struct ParsedExecArgs {
    alias: String,
    session: Option<String>,
    cwd: Option<String>,
    force_shell: bool,
    timeout_secs: Option<u64>,
    json_out: bool,
    cmd_parts: Vec<String>,
}

fn parse_exec_or_run_args(
    args: &[String],
    require_session_positional: bool,
) -> Result<Option<ParsedExecArgs>, String> {
    if args.first().is_some_and(|a| a == "-h" || a == "--help") {
        return Ok(None);
    }
    let min_len = if require_session_positional { 3 } else { 2 };
    if args.len() < min_len {
        return Err(if require_session_positional {
            "Usage: omtc device run <alias> <session_name|session_id> [--cwd <dir>] [--sh|-c] [--timeout <secs>] [--json] [--] <command> [args...]".into()
        } else {
            "Usage: omtc device exec <alias> [--cwd <dir>] [-s|--session <name|id>] [--sh|-c] [--timeout <secs>] [--json] [--] <command> [args...]".into()
        });
    }
    let alias = args[0].clone();
    let mut session: Option<String> = if require_session_positional {
        Some(args[1].clone())
    } else {
        None
    };
    let mut cwd: Option<String> = None;
    let mut force_shell = false;
    let mut timeout_secs: Option<u64> = None;
    let mut json_out = false;
    let mut cmd_parts: Vec<String> = Vec::new();

    let mut i = if require_session_positional { 2 } else { 1 };
    while i < args.len() {
        match args[i].as_str() {
            "--sh" | "-c" => {
                force_shell = true;
                i += 1;
            }
            "--cwd" => {
                let Some(v) = args.get(i + 1) else {
                    return Err("--cwd requires a directory".into());
                };
                cwd = Some(v.clone());
                i += 2;
            }
            "-s" | "--session" if !require_session_positional => {
                let Some(v) = args.get(i + 1) else {
                    return Err("--session requires a session name or ID".into());
                };
                session = Some(v.clone());
                i += 2;
            }
            "--timeout" => {
                let Some(v) = args.get(i + 1) else {
                    return Err("--timeout requires seconds".into());
                };
                let secs = v
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --timeout '{v}'"))?;
                timeout_secs = Some(secs);
                i += 2;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            "--" => {
                cmd_parts.extend_from_slice(&args[i + 1..]);
                break;
            }
            "-h" | "--help" => {
                return Ok(None);
            }
            other if other.starts_with('-') => {
                return Err(format!(
                    "unknown option '{other}' (use `--` before command flags)"
                ));
            }
            _ => {
                cmd_parts.extend_from_slice(&args[i..]);
                break;
            }
        }
    }

    if cmd_parts.is_empty() {
        return Err("command is required".into());
    }

    Ok(Some(ParsedExecArgs {
        alias,
        session,
        cwd,
        force_shell,
        timeout_secs,
        json_out,
        cmd_parts,
    }))
}

async fn cmd_device_exec(args: &[String]) {
    if args.iter().take_while(|a| a.as_str() != "--").any(|a| a == "--json") {
        set_json_output(true);
    }
    let parsed = match parse_exec_or_run_args(args, false) {
        Ok(Some(p)) => p,
        Ok(None) => {
            println!("{}", device_help_text(Some("exec")).unwrap());
            return;
        }
        Err(msg) => fail_exit(2, msg),
    };
    set_json_output(parsed.json_out);
    execute_remote_command(parsed).await;
}

async fn cmd_device_run(args: &[String]) {
    if args.iter().take_while(|a| a.as_str() != "--").any(|a| a == "--json") {
        set_json_output(true);
    }
    let parsed = match parse_exec_or_run_args(args, true) {
        Ok(Some(p)) => p,
        Ok(None) => {
            println!("{}", device_help_text(Some("run")).unwrap());
            return;
        }
        Err(msg) => fail_exit(2, msg),
    };
    set_json_output(parsed.json_out);
    execute_remote_command(parsed).await;
}

async fn execute_remote_command(parsed: ParsedExecArgs) {
    let (cmd, cmd_args, use_shell) = prepare_run_command(&parsed.cmd_parts, parsed.force_shell);
    let (device, mut client, _) = connect_authenticated_device(&parsed.alias).await;

    let resolved_session_id: Option<String> = if let Some(ref session_arg) = parsed.session {
        let (sessions, _) = fetch_all_remote_sessions(&mut client).await;
        match select_remote_session(&device.alias, &sessions, Some(session_arg), "exec").await {
            Some(s) => Some(s.id),
            None => {
                client.close().await;
                return;
            }
        }
    } else {
        None
    };

    let req_id = omt_common::crypto::random_hex(12);
    let payload = serde_json::json!({
        "op": "exec_start",
        "session_id": resolved_session_id.as_deref().unwrap_or(""),
        "cwd": parsed.cwd,
        "cmd": cmd,
        "args": cmd_args,
        "shell": use_shell,
        "timeout_secs": parsed.timeout_secs,
    });
    if let Err(e) = client
        .send_msg(&TerminalMessage {
            msg_type: "list_sessions".into(),
            session_id: DEVICE_CONTROL_SID.into(),
            req_id: req_id.clone(),
            data: payload.to_string(),
            ..Default::default()
        })
        .await
    {
        fail_exit(1, format!("sending remote exec request: {e}"));
    }

    let (sender, mut receiver) = client.into_split();
    let mut cancel_sent = false;
    let mut stdout_buf: Vec<u8> = Vec::new();
    let mut stderr_buf: Vec<u8> = Vec::new();
    let mut remote_cwd: Option<String> = None;
    let mut remote_error: Option<String> = None;
    let mut timed_out = false;

    let exit_code: i32 = loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c(), if !cancel_sent => {
                cancel_sent = true;
                let cancel_id = omt_common::crypto::random_hex(8);
                let _ = sender.send_msg(&TerminalMessage {
                    msg_type: "list_sessions".into(),
                    session_id: DEVICE_CONTROL_SID.into(),
                    req_id: cancel_id,
                    data: serde_json::json!({
                        "op": "exec_cancel",
                        "exec_req_id": req_id,
                    }).to_string(),
                    ..Default::default()
                }).await;
            }
            ev = receiver.recv_event() => {
                match ev {
                    Ok(None) => {
                        remote_error = Some("remote device closed connection before command finished".into());
                        break 2;
                    }
                    Err(e) => {
                        remote_error = Some(e.to_string());
                        break 2;
                    }
                    Ok(Some(ViewerEvent::ListSessionsReply { sid, req_id: rid, data }))
                        if sid == DEVICE_CONTROL_SID && rid == req_id =>
                    {
                        let Ok(val) = serde_json::from_str::<serde_json::Value>(&data) else {
                            remote_error = Some("invalid remote exec response".into());
                            break 2;
                        };
                        if let Some(ev_type) = val.get("exec_event").and_then(|v| v.as_str()) {
                            match ev_type {
                                "stdout" => {
                                    if let Some(b64) = val.get("data_b64").and_then(|v| v.as_str())
                                        && let Ok(bytes) = STANDARD.decode(b64)
                                    {
                                        if parsed.json_out {
                                            stdout_buf.extend_from_slice(&bytes);
                                        } else {
                                            let _ = write_stdout_bytes(&bytes);
                                        }
                                    }
                                }
                                "stderr" => {
                                    if let Some(b64) = val.get("data_b64").and_then(|v| v.as_str())
                                        && let Ok(bytes) = STANDARD.decode(b64)
                                    {
                                        if parsed.json_out {
                                            stderr_buf.extend_from_slice(&bytes);
                                        } else {
                                            let _ = write_stderr_bytes(&bytes);
                                        }
                                    }
                                }
                                "exit" => {
                                    remote_cwd = val
                                        .get("cwd")
                                        .and_then(|v| v.as_str())
                                        .map(ToOwned::to_owned);
                                    let code = val
                                        .get("exit_code")
                                        .and_then(|v| v.as_i64())
                                        .unwrap_or(1) as i32;
                                    break code;
                                }
                                "error" => {
                                    let raw_msg = val
                                        .get("error")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("remote exec failed");
                                    let msg = if raw_msg == "session_id is required" && resolved_session_id.is_none() {
                                        format!(
                                            "remote omtc on '{}' does not yet support sessionless `device exec` (upgrade remote omtc, or pass `-s <session>`)",
                                            device.alias
                                        )
                                    } else {
                                        raw_msg.to_string()
                                    };
                                    if msg.contains("timed out") {
                                        timed_out = true;
                                    }
                                    remote_error = Some(msg);
                                    break if cancel_sent { 130 } else { 1 };
                                }
                                _ => {}
                            }
                        } else if let Some(err) = val.get("error").and_then(|v| v.as_str()) {
                            let msg = if err == "session_catalog_unavailable" {
                                format!(
                                    "remote omtc on '{}' does not support remote exec (upgrade remote omtc)",
                                    device.alias
                                )
                            } else {
                                format!("remote device returned '{err}'")
                            };
                            remote_error = Some(msg);
                            break 1;
                        }
                    }
                    _ => {}
                }
            }
        }
    };

    sender.close().await;
    if parsed.json_out {
        println!(
            "{}",
            serde_json::json!({
                "ok": remote_error.is_none() && exit_code == 0,
                "device": device.alias,
                "session_id": resolved_session_id,
                "cwd": remote_cwd.or(parsed.cwd),
                "cmd": cmd,
                "args": cmd_args,
                "shell": use_shell,
                "exit_code": exit_code,
                "stdout": String::from_utf8_lossy(&stdout_buf),
                "stderr": String::from_utf8_lossy(&stderr_buf),
                "timed_out": timed_out,
                "cancelled": cancel_sent,
                "error": remote_error,
            })
        );
    } else if let Some(msg) = remote_error {
        eprintln!("Error: {msg}");
    }
    if exit_code != 0 {
        std::process::exit(normalize_exit_code(exit_code));
    }
}

pub(crate) fn prepare_run_command(
    parts: &[String],
    force_shell: bool,
) -> (String, Vec<String>, bool) {
    if force_shell {
        return (parts[0].clone(), parts[1..].to_vec(), true);
    }
    if parts.len() == 1 && looks_like_shell_expr(&parts[0]) {
        return (parts[0].clone(), Vec::new(), true);
    }
    (parts[0].clone(), parts[1..].to_vec(), false)
}

fn looks_like_shell_expr(s: &str) -> bool {
    s.chars().any(|c| {
        c.is_whitespace()
            || matches!(
                c,
                '|' | '&' | ';' | '>' | '<' | '$' | '`' | '(' | ')' | '*' | '?' | '\'' | '"'
            )
    })
}

// ---------------------------------------------------------------------------
// omtc device close <alias> <session_name|session_id>
// ---------------------------------------------------------------------------

async fn cmd_device_close(args: &[String]) {
    let mut positional: Vec<String> = Vec::new();
    let mut json_out = false;
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{}", device_help_text(Some("close")).unwrap());
                return;
            }
            "--json" => {
                json_out = true;
                set_json_output(true);
            }
            other if other.starts_with('-') => {
                fail_exit(2, format!("unknown option '{other}'"));
            }
            other => positional.push(other.to_string()),
        }
    }
    if positional.len() != 2 {
        fail_exit(2, "Usage: omtc device close <alias> <session_name|session_id> [--json]");
    }
    let alias = &positional[0];
    let target = &positional[1];

    let (device, mut client, client_key) = connect_authenticated_device(alias).await;
    let trust = device.trust().unwrap_or_else(|e| fail_exit(1, e));
    let (sessions, _) = fetch_all_remote_sessions(&mut client).await;
    let chosen = match select_remote_session(&device.alias, &sessions, Some(target), "close").await {
        Some(s) => s,
        None => {
            client.close().await;
            return;
        }
    };

    // 1. Mark deleted in remote device catalog (persisted & synced to all viewers).
    if let Err(e) = client
        .catalog_request(
            &serde_json::json!({ "op": "delete", "id": chosen.id }),
            CATALOG_TIMEOUT,
        )
        .await
    {
        client.close().await;
        fail_exit(1, format!("closing session on '{}': {e}", device.alias));
    }

    // 2. If running, also send immediate encrypted TypeKill so the PTY exits
    //    right away instead of waiting for the catalog maintenance tick.
    if chosen.is_live() && !chosen.is_acp() {
        let _ = client.kill_session(&chosen.id, &client_key, &trust).await;
    }
    client.close().await;

    if json_out {
        println!(
            "{}",
            serde_json::json!({
                "ok": true,
                "device": device.alias,
                "session_id": chosen.id,
                "name": chosen.display_label(),
                "closed": true,
            })
        );
    } else {
        println!(
            "closed session {} ({}) on '{}'",
            id_prefix(&chosen.id),
            chosen.display_label(),
            device.alias
        );
    }
}

// ---------------------------------------------------------------------------
// Session matching & interactive duplicate-name picker
// ---------------------------------------------------------------------------

/// Match a session selector by:
///   1. Exact `id` match
///   2. Unique `id` prefix match
///   3. Exact `name` match (if multiple sessions share the same `name`, returns
///      `SessionMatch::Ambiguous` so TTY can prompt the user to pick!)
pub(crate) fn resolve_remote_session(
    sessions: &[RemoteSession],
    query: &str,
) -> SessionMatch {
    if let Some(exact) = sessions.iter().find(|s| s.id == query) {
        return SessionMatch::Single(exact.id.clone());
    }
    let id_matches: Vec<&RemoteSession> = sessions
        .iter()
        .filter(|s| s.id.starts_with(query))
        .collect();
    if id_matches.len() == 1 {
        return SessionMatch::Single(id_matches[0].id.clone());
    }
    if id_matches.len() > 1 {
        return SessionMatch::Ambiguous {
            reason: format!("multiple sessions match ID prefix '{query}'"),
            candidates: id_matches.iter().map(|s| s.id.clone()).collect(),
        };
    }

    let name_matches: Vec<&RemoteSession> = sessions
        .iter()
        .filter(|s| !s.name.is_empty() && s.name == query)
        .collect();
    match name_matches.len() {
        1 => SessionMatch::Single(name_matches[0].id.clone()),
        n if n > 1 => SessionMatch::Ambiguous {
            reason: format!("multiple sessions share the name '{query}'"),
            candidates: name_matches.iter().map(|s| s.id.clone()).collect(),
        },
        _ => SessionMatch::NotFound(format!("no session matches '{query}'")),
    }
}

async fn select_remote_session(
    alias: &str,
    sessions: &[RemoteSession],
    target: Option<&str>,
    action: &str,
) -> Option<RemoteSession> {
    let tty = term_raw::is_tty();
    match target {
        None => {
            if sessions.is_empty() {
                eprintln!("no attachable sessions on device '{alias}'");
                std::process::exit(1);
            }
            if tty {
                let id = run_remote_picker(alias, sessions, action).await?;
                sessions.iter().find(|s| s.id == id).cloned()
            } else {
                print_remote_session_table(alias, sessions);
                eprintln!("non-interactive terminal: specify <session_name|session_id>");
                std::process::exit(1);
            }
        }
        Some(q) => match resolve_remote_session(sessions, q) {
            SessionMatch::Single(id) => sessions.iter().find(|s| s.id == id).cloned(),
            SessionMatch::NotFound(msg) => {
                fail_exit(
                    1,
                    format!("{msg} on device '{alias}'; run `omtc device ls {alias}` to list sessions"),
                );
            }
            SessionMatch::Ambiguous { reason, candidates } => {
                let subset: Vec<RemoteSession> = sessions
                    .iter()
                    .filter(|s| candidates.contains(&s.id))
                    .cloned()
                    .collect();
                if tty && !is_json_output() {
                    let id = run_remote_picker(alias, &subset, action).await?;
                    subset.into_iter().find(|s| s.id == id)
                } else if is_json_output() {
                    println!(
                        "{}",
                        serde_json::json!({
                            "ok": false,
                            "error": format!("{reason} on '{alias}'; specify a unique session ID"),
                            "candidates": sorted_remote_sessions(&subset).into_iter().map(|s| serde_json::json!({
                                "id": s.id, "name": s.name, "status": s.status
                            })).collect::<Vec<_>>(),
                        })
                    );
                    std::process::exit(1);
                } else {
                    eprintln!("{reason} on '{alias}'; specify a session ID:");
                    for s in sorted_remote_sessions(&subset) {
                        eprintln!(
                            "  {:<8}  {:<8}  {:<24}  {}",
                            id_prefix(&s.id),
                            s.status,
                            truncate_chars(s.display_label(), 24),
                            s.id
                        );
                    }
                    std::process::exit(1);
                }
            }
        },
    }
}

async fn run_remote_picker(
    alias: &str,
    initial: &[RemoteSession],
    action: &str,
) -> Option<String> {
    let mut sessions: Vec<RemoteSession> = initial.to_vec();
    sessions.sort_by(|a, b| b.updated_ms.cmp(&a.updated_ms).then_with(|| a.id.cmp(&b.id)));
    let mut selected = 0usize;
    let mut drawn_lines = 0usize;

    let _raw = match RawGuard::enter() {
        Ok(guard) => guard,
        Err(e) => {
            eprintln!("[omtc] raw mode unavailable ({e}); cannot show picker");
            return None;
        }
    };
    let mut screen = PickerScreen::hide_cursor();
    loop {
        drawn_lines = render_remote_picker(alias, action, &sessions, selected, drawn_lines);
        screen.set_drawn(drawn_lines);
        match read_picker_key().await {
            PickerKey::Up => {
                selected = selected.saturating_sub(1);
            }
            PickerKey::Down => {
                if selected + 1 < sessions.len() {
                    selected += 1;
                }
            }
            PickerKey::Enter => {
                return sessions.get(selected).map(|s| s.id.clone());
            }
            PickerKey::Refresh => {}
            PickerKey::Quit => return None,
        }
    }
}

fn render_remote_picker(
    alias: &str,
    action: &str,
    sessions: &[RemoteSession],
    selected: usize,
    drawn_lines: usize,
) -> usize {
    let mut out = String::new();
    let (cols, rows) = term_raw::terminal_size().unwrap_or((80, 24));
    let cols = cols as usize;
    let rows = rows as usize;

    let overhead = 5;
    let list_height = sessions.len().clamp(1, rows.saturating_sub(overhead).max(1));
    let window_start = if sessions.len() <= list_height {
        0
    } else {
        let half = list_height / 2;
        selected
            .saturating_sub(half)
            .min(sessions.len() - list_height)
    };

    out.push_str(&format!(
        "omtc device {action} ({alias}) — {} matching session(s), ↑/↓ select, Enter confirm\r\n",
        sessions.len()
    ));
    out.push_str(&format!(
        "  {:<8}  {:<8}  {:<22}  {}\r\n",
        "ID", "STATUS", "NAME", "CMD / CWD"
    ));
    for (i, s) in sessions
        .iter()
        .enumerate()
        .skip(window_start)
        .take(list_height)
    {
        let info = match (&s.cmd, &s.cwd) {
            (c, Some(d)) if !c.is_empty() && !d.is_empty() => format!("{c} ({d})"),
            (c, _) if !c.is_empty() => c.clone(),
            (_, Some(d)) if !d.is_empty() => d.clone(),
            _ => "-".to_string(),
        };
        let row = format!(
            "{:<8}  {:<8}  {:<22}  {}",
            id_prefix(&s.id),
            truncate_chars(&s.status, 8),
            truncate_chars(s.display_label(), 22),
            truncate_chars(&info, cols.saturating_sub(48).max(12))
        );
        if i == selected {
            out.push_str(&format!("\x1b[7m▸ {}\x1b[0m\r\n", row));
        } else {
            out.push_str(&format!("  {}\r\n", row));
        }
    }
    if window_start + list_height < sessions.len() {
        out.push_str(&format!(
            "  … {} more\r\n",
            sessions.len() - window_start - list_height
        ));
    }
    out.push_str("  ↑/↓ or j/k select · Enter confirm · q quit\r\n");

    let mut stdout = std::io::stdout();
    let mut preamble = String::new();
    if drawn_lines > 0 {
        preamble.push_str(&format!("\r\x1b[{}A\x1b[J", drawn_lines));
    } else {
        preamble.push_str("\x1b[J");
    }
    let _ = stdout.write_all(preamble.as_bytes());
    let _ = stdout.write_all(out.as_bytes());
    let _ = stdout.flush();

    out.lines().count()
}

// ---------------------------------------------------------------------------
// Shared connection & catalog helpers
// ---------------------------------------------------------------------------

async fn connect_with_error(device: &SavedDevice) -> ViewerClient {
    let target = device.connect_target();
    match ViewerClient::connect(&target, CONNECT_TIMEOUT).await {
        Ok(c) => c,
        Err(e) => fail_exit(1, format!("connecting to device '{}': {e}", device.alias)),
    }
}

async fn connect_authenticated_device(
    alias: &str,
) -> (SavedDevice, ViewerClient, PrivateKey) {
    let store_path = default_devices_path();
    let device = match get_device_at(&store_path, alias) {
        Ok(Some(d)) => d,
        Ok(None) => fail_exit(
            1,
            format!(
                "unknown device alias '{alias}' (run `omtc device ls` or `omtc device add {alias}`)"
            ),
        ),
        Err(e) => fail_exit(1, format!("reading devices store: {e}")),
    };
    let client_key = load_client_identity(device.identity_path.as_deref().map(Path::new));
    let trust = device.trust().unwrap_or_else(|e| fail_exit(1, e));
    let mut client = connect_with_error(&device).await;
    if let ConnectedVia::Direct(ref addr) = *client.via() {
        let _ = update_last_address_at(&store_path, &device.alias, addr);
    }
    if let Err(e) = client
        .authenticate_sid(DEVICE_CONTROL_SID, &client_key, &AuthMode::AuthorizedKeys, &trust)
        .await
    {
        client.close().await;
        if is_json_output() {
            let pubkey = if matches!(e, ViewerAuthError::Unauthorized(_)) {
                format_openssh_pubkey(&client_key).ok()
            } else {
                None
            };
            println!(
                "{}",
                serde_json::json!({
                    "ok": false,
                    "error": format!("authenticating to '{}': {e}", device.alias),
                    "pubkey": pubkey,
                })
            );
            std::process::exit(1);
        }
        eprintln!("Error authenticating to '{}': {e}", device.alias);
        if matches!(e, ViewerAuthError::Unauthorized(_))
            && let Ok(pub_line) = format_openssh_pubkey(&client_key)
        {
            eprintln!("Add this public key to remote ~/.ssh/authorized_keys:\n  {pub_line}");
        }
        std::process::exit(1);
    }
    (device, client, client_key)
}

async fn fetch_all_remote_sessions(
    client: &mut ViewerClient,
) -> (Vec<RemoteSession>, Option<String>) {
    let mut all: Vec<RemoteSession> = Vec::new();
    let mut after = String::new();
    let mut client_os: Option<String> = None;

    for _ in 0..32 {
        let reply = match client
            .catalog_request(
                &serde_json::json!({ "op": "list", "after": after }),
                CATALOG_TIMEOUT,
            )
            .await
        {
            Ok(v) => v,
            Err(e) => {
                eprintln!("Error listing remote sessions: {e}");
                std::process::exit(1);
            }
        };
        if let Some(err) = reply.get("error").and_then(|v| v.as_str()) {
            eprintln!("Error listing remote sessions: {err}");
            std::process::exit(1);
        }
        if client_os.is_none() {
            client_os = reply
                .get("client_os")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
        }
        if let Some(arr) = reply.get("sessions").and_then(|v| v.as_array()) {
            for item in arr {
                if let Ok(sess) = serde_json::from_value::<RemoteSession>(item.clone())
                    && !all.iter().any(|existing| existing.id == sess.id)
                {
                    all.push(sess);
                }
            }
        }
        match reply.get("next").and_then(|v| v.as_str()) {
            Some(cursor) if !cursor.is_empty() && cursor != after => {
                after = cursor.to_string();
            }
            _ => break,
        }
    }
    (all, client_os)
}

fn sorted_remote_sessions(sessions: &[RemoteSession]) -> Vec<&RemoteSession> {
    let mut v: Vec<&RemoteSession> = sessions.iter().collect();
    v.sort_by(|a, b| b.updated_ms.cmp(&a.updated_ms).then_with(|| a.id.cmp(&b.id)));
    v
}

fn load_client_identity(path: Option<&Path>) -> PrivateKey {
    omtc_lib::identity::load_or_init_runtime_identity(path).unwrap_or_else(|e| {
        eprintln!("Error loading local omtc identity key: {e}");
        std::process::exit(1);
    })
}

fn read_all_stdin_or_exit() -> String {
    let mut buf = String::new();
    if let Err(e) = std::io::stdin().read_to_string(&mut buf) {
        eprintln!("Error reading stdin: {e}");
        std::process::exit(1);
    }
    if buf.trim().is_empty() {
        eprintln!("Error: empty input on stdin");
        std::process::exit(1);
    }
    buf
}

fn prompt_yes_no(prompt: &str) -> bool {
    let mut err = std::io::stderr();
    let _ = write!(err, "{prompt}");
    let _ = err.flush();
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line).is_err() {
        return false;
    }
    matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

fn prompt_password(alias: &str) -> String {
    rpassword::prompt_password(format!("Password for remote device '{alias}': ")).unwrap_or_else(
        |e| {
            eprintln!("Error reading password: {e}");
            std::process::exit(1);
        },
    )
}

fn format_via(via: &ConnectedVia) -> String {
    match via {
        ConnectedVia::Direct(addr) => format!("direct ({addr})"),
        ConnectedVia::Derp(label) => format!("DERP ({label})"),
    }
}

fn default_shell_for_os(os: Option<&str>) -> &'static str {
    match os {
        Some("windows") => "powershell.exe",
        Some("macos") => "zsh",
        _ => "bash",
    }
}

fn generate_uuid_v4() -> String {
    let hex_str = omt_common::crypto::random_hex(16);
    let mut b = [0u8; 16];
    if let Ok(decoded) = hex::decode(&hex_str)
        && decoded.len() == 16
    {
        b.copy_from_slice(&decoded);
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

fn write_stdout_bytes(raw: &[u8]) -> std::io::Result<()> {
    if raw.is_empty() {
        return Ok(());
    }
    let mut out = std::io::stdout().lock();
    out.write_all(raw)?;
    out.flush()
}

fn write_stderr_bytes(raw: &[u8]) -> std::io::Result<()> {
    if raw.is_empty() {
        return Ok(());
    }
    let mut err = std::io::stderr().lock();
    err.write_all(raw)?;
    err.flush()
}

fn normalize_exit_code(code: i32) -> i32 {
    if (1..=255).contains(&code) {
        code
    } else if code == 0 {
        0
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_session(id: &str, name: &str, status: &str) -> RemoteSession {
        RemoteSession {
            id: id.into(),
            name: name.into(),
            cmd: "bash".into(),
            status: status.into(),
            cwd: Some("/tmp".into()),
            session_kind: None,
            updated_ms: 0,
        }
    }

    #[test]
    fn resolves_exact_id_prefix_unique_name_and_duplicate_name() {
        let sessions = vec![
            mk_session("aaaa1111-0000-0000-0000-000000000001", "work", "running"),
            mk_session("aaaa2222-0000-0000-0000-000000000002", "work", "running"),
            mk_session("bbbb3333-0000-0000-0000-000000000003", "build", "running"),
        ];

        assert_eq!(
            resolve_remote_session(&sessions, "aaaa1111-0000-0000-0000-000000000001"),
            SessionMatch::Single("aaaa1111-0000-0000-0000-000000000001".into())
        );
        assert_eq!(
            resolve_remote_session(&sessions, "aaaa1"),
            SessionMatch::Single("aaaa1111-0000-0000-0000-000000000001".into())
        );
        assert_eq!(
            resolve_remote_session(&sessions, "build"),
            SessionMatch::Single("bbbb3333-0000-0000-0000-000000000003".into())
        );
        match resolve_remote_session(&sessions, "work") {
            SessionMatch::Ambiguous { candidates, .. } => {
                assert_eq!(candidates.len(), 2);
            }
            other => panic!("expected Ambiguous for duplicate name, got {other:?}"),
        }
        match resolve_remote_session(&sessions, "aaaa") {
            SessionMatch::Ambiguous { candidates, .. } => {
                assert_eq!(candidates.len(), 2);
            }
            other => panic!("expected Ambiguous for shared ID prefix, got {other:?}"),
        }
        assert!(matches!(
            resolve_remote_session(&sessions, "nope"),
            SessionMatch::NotFound(_)
        ));
    }

    #[test]
    fn prepare_run_command_preserves_argv_and_detects_single_shell_expr() {
        let (c, a, sh) = prepare_run_command(&["git".into(), "status".into(), "-s".into()], false);
        assert_eq!(c, "git");
        assert_eq!(a, vec!["status", "-s"]);
        assert!(!sh);

        let (c, a, sh) = prepare_run_command(&["echo hi && pwd".into()], false);
        assert_eq!(c, "echo hi && pwd");
        assert!(a.is_empty());
        assert!(sh);

        let (c, a, sh) = prepare_run_command(&["pwd".into()], false);
        assert_eq!(c, "pwd");
        assert!(a.is_empty());
        assert!(!sh);

        let (c, a, sh) = prepare_run_command(&["echo $HOME".into()], true);
        assert_eq!(c, "echo $HOME");
        assert!(a.is_empty());
        assert!(sh);
    }

    #[test]
    fn device_help_covers_every_subcommand_and_exec_arg_parser() {
        for sub in [
            None,
            Some("help"),
            Some("exec"),
            Some("run"),
            Some("new"),
            Some("ls"),
            Some("add"),
            Some("rm"),
            Some("pubkey"),
            Some("attach"),
            Some("close"),
        ] {
            let txt = device_help_text(sub).expect("help text present");
            assert!(txt.contains("Usage:"), "missing Usage for {sub:?}");
        }
        assert!(device_help_text(Some("nonexistent")).is_none());

        let parsed = parse_exec_or_run_args(
            &[
                "box1".into(),
                "--cwd".into(),
                "~/proj".into(),
                "--json".into(),
                "--timeout".into(),
                "30".into(),
                "--".into(),
                "ls".into(),
                "-la".into(),
            ],
            false,
        )
        .unwrap()
        .unwrap();
        assert_eq!(parsed.alias, "box1");
        assert_eq!(parsed.session, None);
        assert_eq!(parsed.cwd.as_deref(), Some("~/proj"));
        assert_eq!(parsed.timeout_secs, Some(30));
        assert!(parsed.json_out);
        assert_eq!(parsed.cmd_parts, vec!["ls", "-la"]);

        let with_sess = parse_exec_or_run_args(
            &[
                "box1".into(),
                "-s".into(),
                "dev".into(),
                "-c".into(),
                "pwd && ls".into(),
            ],
            false,
        )
        .unwrap()
        .unwrap();
        assert_eq!(with_sess.session.as_deref(), Some("dev"));
        assert!(with_sess.force_shell);
        assert_eq!(with_sess.cmd_parts, vec!["pwd && ls"]);

        let run_parsed = parse_exec_or_run_args(
            &[
                "box1".into(),
                "dev".into(),
                "--json".into(),
                "git".into(),
                "status".into(),
            ],
            true,
        )
        .unwrap()
        .unwrap();
        assert_eq!(run_parsed.session.as_deref(), Some("dev"));
        assert!(run_parsed.json_out);
        assert_eq!(run_parsed.cmd_parts, vec!["git", "status"]);
    }
}

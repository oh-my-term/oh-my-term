pub(crate) const TAILSCALE_USAGE: &str = "omtc tailscale status
omtc tailscale use official [--no-restart]
omtc tailscale use custom --derp <url> [--ip-derp] [--cert-sha256 <pin>] [--sni <host>] [--derp-map <file|json>] [--no-restart]
omtc tailscale use trial [--no-restart]
omtc tailscale test --derp <url> [--ip-derp]
omtc tailscale set-derp --derp <url> [--ip-derp] [--cert-sha256 <pin>] [--sni <host>]
omtc tailscale set-derp --derp-map <file|json> [--no-restart]
omtc tailscale clear-derp [--no-restart]

Profiles for `omtc tailscale use`:
  official   Reuse official Tailscale account direct/relay (recommended)
  custom     Use your own self-hosted DERP / omts relay (recommended; better relay quality, no device limit)
  trial      Use OMT trial DERP discovery (txt://stun.ohmyterm.com) for quick setup

Use status to see the active profile, local Tailscale IPs, node key, saved servers and connection YAML.
Use test to check latency and the server certificate fingerprint.
To switch modes, run `omtc mode tailscale --derp <url>`.";

pub(crate) fn cmd_help(args: &[String]) {
    match args.first().map(String::as_str) {
        None | Some("help") => print_usage(),
        Some(cmd) => match help_text(cmd) {
            Some(text) => println!("{}", text),
            None => {
                eprintln!("unknown command: {}", cmd);
                print_usage();
                std::process::exit(1);
            }
        },
    }
}

pub(crate) fn help_text(cmd: &str) -> Option<&'static str> {
    Some(match cmd {
        "start" => "omtc start [--device-relay] [--direct [--listen <ip:port>] [--authorized-keys <path>]]

Start the transport in the foreground. A healthy transport keeps running.
Use --direct for authenticated omtn connections without an omts account.
The default listener accepts IPv4 and IPv6 on [::]:4222 and tries up to 4242
if busy. Use --authorized-keys to choose the file of permitted viewer keys.
Use --device-relay to accept connections through the registered omts.",
        "stop" => "omtc stop [-y|--yes]

Stop the transport, end all terminal sessions and interrupt Agent tasks. Use -y to skip confirmation.",
        "takeover" => "omtc takeover

Replace the transport and keep all terminal sessions running.",
        "restart" => "omtc restart [-y|--yes]

Restart the transport and session holder. All open sessions end.
To keep them, run `omtc takeover`. Use -y to skip confirmation.",
        "resume" => "omtc resume

Reconnect after an administrator reactivates your account. Local sessions stay
open. If the account is still disabled, omtc pauses again.",
        "status" => "omtc status

Show the registered server, running processes, versions and autostart settings.",
        "upgrade" | "force-self-update" => "omtc upgrade [-y|--yes] [--version <version>] [--release-host <url>] [--restart-holder]

Verify and install the signed update. Use -y to skip confirmation.
Use --version to request an exact newer signed release, including pre-releases
such as 5.9.0-beta.1. A missing version never falls back to latest.
The session holder preserves active sessions and updates automatically once idle.
Older holders require all viewers to disconnect for at least five minutes.
To apply holder fixes immediately, run
`omtc restart` or pass --restart-holder during the upgrade. Both end sessions.
With no update available, --restart-holder has no effect.",
        "ls" => "omtc ls

List local sessions, their IDs, commands and last lines. This starts the local
session holder if needed. An empty holder exits after 15–20 seconds with no viewers.",
        "attach" => "omtc attach [<id>]

Use an ID or unique prefix. Without an ID, select a session with the arrow keys
and Enter. Press r to refresh or q to quit.
To detach, press Ctrl+A then D. Use Ctrl+A then A to send a literal Ctrl+A,
or Ctrl+A then ? for help. Other viewers may stay attached.",
        "version" => "omtc version

Print the installed omtc version.",
        "init" => "omtc init --bootstrap-only [--identity-algorithm p384|ed25519]
omtc init --release-pubkey <base64> [--release-host <url>] [--identity <path>] [--force]

Create or show the 16-digit hexadecimal device fingerprint for first use.
Use --bootstrap-only if you do not need to configure signed updates.",
        "register" => "omtc register [-n <name>] (-c <url/token> | -s <server-url> -r <reg-token> | --stdin-creds)
              [--release-pubkey <base64>] [--release-host <url>] [--insecure] [-y|--yes]

Register with omts. Check the displayed server address before confirming.
Use --stdin-creds to read credentials from one JSON line on standard input.
Long options include --name, --code, --server-url and --reg-token.",
        "mode" => "omtc mode status
omtc mode direct [--listen <ip:port> | --default-listen] [--authorized-keys <path>] [--keep-omts]
omtc mode tailscale [--derp <url>] [--ip-derp] [--cert-sha256 <pin>] [--sni <host>] [--stun-port <port>] [--derp-map <file|json>]
omtc mode omts [--code <url/token> | --server-url <url> --reg-token <token> | --stdin-creds] [--device-relay] [-y]

Mode changes preserve open sessions. Use --no-restart to save without restarting.
For tailscale or omts, use --direct or --no-direct to control direct access.
Switching away from omts deregisters this device unless you use direct --keep-omts.
If the server is offline, retry later with `omtc deregister`.",
        "deregister" => "omtc deregister [--clear]

Retry pending device removals. Use --clear to discard local retry records.",
        "re-register" => "omtc re-register

Remove the pinned release signing key so a trusted installer can replace it.",
        "uninstall" => "omtc uninstall

Remove autostart entries, unregister the device, end all sessions and delete
the local configuration and device identity.",
        "autostart" => "omtc autostart <on|off|status>

Manage startup with cron on Linux, launchd on macOS or Task Scheduler on Windows.
The aliases enable and disable also work. On macOS use enable --system for boot
or enable --user for login. Linux also supports pause and resume.",
        "tofu" => "omtc tofu [--identity <path>]

Show available direct addresses, the device fingerprint and its SHA-256 key
fingerprint. You can run this while omtc is online.",
        "tofu-code" => "omtc tofu-code --challenge <hex32> --new-fp <fp> [--at <unix_sec>]

Reproduce the eight-digit trust code for a test challenge.",
        "tailscale" | "ts" => TAILSCALE_USAGE,
        "device" => crate::cmd_device::DEVICE_USAGE,
        "proxy" => crate::cmd_proxy::USAGE,
        "passwd" => "omtc passwd [--clear]

Set or clear the password for device access.",
        "acp" => "omtc acp agents [--json]

List coding agents and whether omtc can start them.",
        "llm" => "omtc llm list [--json]
omtc llm add <id> --url <url> --api-key <key> [--protocol anthropic|openai] [--model <model>]
omtc llm update <id> [--url <url>] [--api-key <key>] [--model <model>]
omtc llm remove <id>",
        _ => return None,
    })
}

pub(crate) fn print_usage() {
    eprint!("{}", print_usage_str());
}

pub(crate) fn print_usage_str() -> &'static str {
    "Usage: omtc <command>   (run `omtc <command> --help` for details)

Sessions
  start         Start the transport
  status        Show processes, versions and autostart settings
  ls            List local sessions
  attach [id]   Open a local session (detach with Ctrl+A then D)
  device        Manage remote omtc devices & run commands (add/ls/exec/new/attach/run/close/help)
  takeover      Restart the transport and keep sessions
  restart [-y]  Restart everything and end sessions
  stop [-y]     Stop everything and end sessions
  resume        Reconnect after account reactivation

Connections and setup
  init          Create or show the device fingerprint
  tofu          Show addresses and identity fingerprints
  mode          Inspect or switch connection mode
  tailscale     Inspect or configure DERP servers
  proxy         Show or change the WebSocket proxy
  register      Register this device with omts
  deregister    Retry pending device removals
  passwd        Set or clear the device password
  autostart     Configure automatic startup
  acp           List installed coding agents
  llm           Manage model providers

Maintenance
  version       Print the omtc version
  upgrade [-y]  Install a signed update
  re-register   Reset the trusted release signing key
  uninstall     Unregister this device and delete local data

Internal: internal, pty-holder, tofu-code (dev)
"
}

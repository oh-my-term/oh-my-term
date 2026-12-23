use axum::serve::ListenerExt;

mod auth;
mod auth_reject_cache;
mod config_cli;
mod cookie;
mod derp_server;
mod e2e_lease;
mod error_codes;
mod feishu;
mod file_relay;
mod handler_account;
mod handler_admin;
mod handler_admin_settings;
mod handler_admin_users;
mod handler_auth;
mod handler_devices;
mod handler_diagnostics;
mod handler_e2e;
mod handler_nodes;
mod handler_oauth_json;
mod handler_peers;
mod handler_signed_meta;
mod handler_terminal;
mod handler_user;
mod inactivity;
mod jwt;
mod log_ring_buffer;
mod login_tickets;
mod metrics;
mod net;
mod node_tick;
mod notify;
mod notify_templates;
mod oauth;
mod oauth_link_state;
mod output_safety;
mod p2p_policy;
mod ratelimit;
mod remote_debug;
mod server;
mod state;
mod handler_derp;
mod confirmation;
mod stun;
mod device_relay;
mod ws_relay;

#[cfg(test)]
mod node_tick_tests;
#[cfg(test)]
pub(crate) mod test_tracing;
#[cfg(test)]
pub(crate) mod test_utils;
#[cfg(test)]
mod session_cookie_tests;
#[cfg(test)]
mod origin_gate_tests;

use clap::Parser;
mod migration;
mod token;
use migration::{migrate_legacy_oauth_callbacks, run_migration};
use server::{AppState, ServerConfig};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub use server::AppState as AppStateExport;

/// Reject ad-hoc plaintext exposure to the network. We allow:
///   1. loopback binds (no TLS needed — only the local host can reach it)
///   2. any bind when TLS is configured on omts itself
///   3. any bind when the operator explicitly opted in with
///      `--allow-plaintext-listen` (e.g. a same-host nginx terminates TLS).
fn validate_listen_security(
    listen: &str,
    tls_configured: bool,
    allow_plaintext: bool,
) -> Result<(), String> {
    if tls_configured || allow_plaintext {
        return Ok(());
    }

    // Strip an optional `host` prefix, leaving `port` for unspecified-host
    // forms like `:8443`. The host is what we care about for loopback checks.
    let host_part: &str = if let Some(stripped) = listen.strip_prefix(':') {
        // `:PORT` form — bare port means bind to all interfaces (0.0.0.0).
        let _ = stripped;
        "0.0.0.0"
    } else if let Some(idx) = listen.rfind(':') {
        &listen[..idx]
    } else {
        // No colon — treat the whole string as host (unlikely but defensive).
        listen
    };

    // Strip brackets from IPv6 literals like `[::1]`.
    let host_trimmed = host_part.trim_start_matches('[').trim_end_matches(']');

    let is_loopback = match host_trimmed.parse::<std::net::IpAddr>() {
        Ok(ip) => ip.is_loopback(),
        Err(_) => host_trimmed == "localhost",
    };

    if is_loopback {
        Ok(())
    } else {
        Err(format!(
            "refusing to bind non-loopback address {listen:?} without TLS. \
             Configure --tls-cert/--tls-key, or pass --allow-plaintext-listen \
             if a same-host reverse proxy terminates TLS."
        ))
    }
}

/// Minimum length for `--test-token`. /auth/test mints an admin JWT for
/// whoever presents the token, so a short token is brute-forceable.
const MIN_TEST_TOKEN_LEN: usize = 32;

fn validate_test_auth_config(
    enable_test_auth: bool,
    test_token: &str,
    env_role: Option<&str>,
) -> Result<(), String> {
    let requested = enable_test_auth && !test_token.is_empty();
    if !requested {
        return Ok(());
    }

    // Default-deny: /auth/test hands out admin sessions without credentials,
    // so it may only run in an environment that explicitly declares itself
    // testing. OMT_ENV_ROLE unset, empty, production, or any other value
    // refuses startup. (Deploy scripts export the role via
    // scripts/load-env.sh; a bare local run must export it too.)
    let role = env_role.unwrap_or("").trim();
    if !role.eq_ignore_ascii_case("testing") && !role.eq_ignore_ascii_case("test") {
        return Err("/auth/test cannot be enabled: OMT_ENV_ROLE must be testing".to_string());
    }

    if test_token.len() < MIN_TEST_TOKEN_LEN {
        return Err(format!(
            "--test-token must be at least {MIN_TEST_TOKEN_LEN} characters"
        ));
    }

    Ok(())
}

/// Write the freshly-generated bootstrap admin password to
/// `<bootstrap_password_dir>/bootstrap-admin-password.txt` with mode 0600.
/// Returns the path on success. Uses `create_new` so we never overwrite an
/// existing file silently.
fn write_bootstrap_password_file(
    bootstrap_dir: &str,
    content: &str,
) -> std::io::Result<std::path::PathBuf> {
    let path = std::path::Path::new(bootstrap_dir).join("bootstrap-admin-password.txt");

    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&path)?;
    use std::io::Write;
    f.write_all(content.as_bytes())?;
    Ok(path)
}

const KDF_SALT_KEY: &str = "crypto_kdf_salt_v1";

/// Returns true iff any row in the DB already stores ciphertext in the v1
/// wire format (the `"v1:"` prefix). Used by [`resolve_or_create_kdf_salt`] to
/// disambiguate:
///
/// - "fresh install" / "first upgrade from v0" → no v1 records yet, generating
///   a salt is safe; legacy v0 records keep decrypting via the SHA-256 key.
/// - "v1 records exist but salt row vanished" → genuine corruption,
///   regenerating would orphan them.
///
/// Today only two fields carry app-level ciphertext:
///   `users.totp_secret_encrypted` and `oauth_providers.app_secret_encrypted`.
async fn any_v1_ciphertext_exists(store: &omts_storage::Store) -> Result<bool, String> {
    let users = store
        .admin_list_users()
        .await
        .map_err(|e| format!("could not scan users for v1 ciphertext: {e}"))?;
    if users
        .iter()
        .any(|u| u.totp_secret_encrypted.starts_with("v1:"))
    {
        return Ok(true);
    }
    let providers = store
        .list_oauth_providers()
        .await
        .map_err(|e| format!("could not scan oauth_providers for v1 ciphertext: {e}"))?;
    if providers
        .iter()
        .any(|p| p.app_secret_encrypted.starts_with("v1:"))
    {
        return Ok(true);
    }
    // Issue #19: the peer trust root's signing key is encrypted too. A root
    // row present with a missing salt must fail closed exactly like the
    // fields above (never silently mint a new root).
    if store
        .peer_root_has_v1_ciphertext()
        .await
        .map_err(|e| format!("could not scan peer_attestation_keys for v1 ciphertext: {e}"))?
    {
        return Ok(true);
    }
    Ok(false)
}

/// Read or generate the per-deployment Argon2 salt. The salt is base64-encoded
/// in the SQLite `config` table and MUST stay stable across restarts —
/// regenerating it orphans every existing v1 ciphertext (OAuth client secrets,
/// TOTP seeds). To prevent that, this function is strictly fail-closed:
///
/// - if the row is present and parses to ≥16 random bytes, use it;
/// - if the row is absent / empty, generate a fresh salt, persist it, and
///   only proceed if the write succeeds — otherwise abort startup so the
///   operator can fix the DB before any v1 data is written;
/// - any other state (DB read error, base64 garbage, short row) is treated as
///   corruption: abort so the operator can investigate, never silently
///   regenerate.
async fn resolve_or_create_kdf_salt(store: &omts_storage::Store) -> Result<Vec<u8>, String> {
    use base64::{Engine, engine::general_purpose::STANDARD as BASE64};

    match store.get_config(KDF_SALT_KEY).await {
        Ok(stored) if stored.is_empty() => {
            // Salt row missing. Generating a new salt is safe iff no record in
            // the DB already depends on it — i.e. no row contains v1
            // ciphertext yet. Three legitimate cases pass this gate:
            //   1. Fresh install (no users, no providers).
            //   2. First upgrade from a pre-Argon2 binary (users/providers
            //      exist but all encrypted fields are still v0 / unprefixed).
            //      A new salt is safe here: legacy v0 records keep decrypting
            //      via the SHA-256 key, and only future writes use the salt.
            // The fail-closed case is corruption: a salt row that was once
            // present has vanished, but rows already written under it remain.
            // We detect that by the `"v1:"` prefix on any encrypted field.
            if any_v1_ciphertext_exists(store).await.map_err(|e| {
                format!(
                    "{KDF_SALT_KEY} missing AND v1-ciphertext probe failed: {e}. \
                     Refusing to continue; cannot tell first-upgrade from \
                     corruption."
                )
            })? {
                return Err(format!(
                    "{KDF_SALT_KEY} is missing but the DB already contains v1 \
                     ciphertext (rows whose encrypted field starts with `v1:`). \
                     Refusing to generate a new salt: those records would become \
                     undecryptable. Restore the {KDF_SALT_KEY} row from a backup \
                     before continuing."
                ));
            }
            use rand::Rng;
            let mut buf = [0u8; 16];
            rand::rng().fill_bytes(&mut buf);
            let encoded = BASE64.encode(buf);
            store
                .set_config(KDF_SALT_KEY, &encoded)
                .await
                .map_err(|e| {
                    format!(
                        "failed to persist {KDF_SALT_KEY}: {e}. Refusing to continue: \
                     an in-memory salt would orphan any v1 ciphertexts written \
                     this run on restart."
                    )
                })?;
            tracing::info!("generated and persisted {}", KDF_SALT_KEY);
            Ok(buf.to_vec())
        }
        Ok(stored) => {
            // Present but must parse cleanly. Any corruption is fatal —
            // silently regenerating would destroy existing v1 data.
            let bytes = BASE64.decode(&stored).map_err(|e| {
                format!(
                    "{KDF_SALT_KEY} present in config table but is not valid base64 ({e}). \
                     Refusing to continue: regenerating would render existing v1 \
                     ciphertexts undecryptable."
                )
            })?;
            if bytes.len() < 16 {
                return Err(format!(
                    "{KDF_SALT_KEY} present in config table but only {} bytes \
                     (expected ≥ 16). Refusing to continue: regenerating would \
                     render existing v1 ciphertexts undecryptable.",
                    bytes.len()
                ));
            }
            Ok(bytes)
        }
        Err(e) => Err(format!(
            "failed to read {KDF_SALT_KEY} from config table: {e}. Refusing to \
             continue: cannot tell missing from corrupt, and silently regenerating \
             would destroy existing v1 ciphertexts."
        )),
    }
}

fn resolve_crypto_secret(
    cli_secret: &str,
    legacy_env_secret: Option<&str>,
    db_secret: Option<String>,
) -> String {
    if !cli_secret.is_empty() {
        cli_secret.to_string()
    } else if let Some(secret) = legacy_env_secret.filter(|secret| !secret.is_empty()) {
        secret.to_string()
    } else {
        db_secret.unwrap_or_default()
    }
}

#[derive(Parser, Debug)]
#[command(name = "omts", about = "Oh My Term Server")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    #[command(flatten)]
    serve: ServeArgs,
}

#[derive(clap::Args, Debug)]
struct ServeArgs {
    /// Listen address. Defaults to `127.0.0.1:8443` (loopback) so a bare
    /// `omts` cannot accidentally bootstrap a credential-leaking plaintext
    /// listener on a public interface. Use `--allow-plaintext-listen` to bind
    /// non-loopback without TLS (e.g. when a same-host reverse proxy
    /// terminates TLS).
    #[arg(long, default_value = "127.0.0.1:8443")]
    listen: String,

    /// Allow a non-loopback `--listen` even when no TLS cert/key is
    /// configured. Required when omts sits behind a same-host reverse proxy
    /// that terminates TLS. Refused by default to avoid ad-hoc plaintext
    /// exposure to the public network.
    #[arg(long, default_value_t = false)]
    allow_plaintext_listen: bool,

    /// MySQL DSN (`mysql://user:pass@host:3306/dbname`). Secrets must reach
    /// omts through the environment (`OMT_DB_URL`), never a command-line
    /// argument (issue #184 P3: args leak through /proc and `docker inspect`).
    #[arg(long, default_value = "", env = "OMT_DB_URL")]
    db_url: String,

    /// Directory for the one-time bootstrap-admin-password.txt (mode 0600,
    /// written before the admin user is created). Point it at a mounted
    /// volume (e.g. `/data`) in container deployments.
    #[arg(long, default_value = ".")]
    bootstrap_password_dir: String,

    /// Registration token (generated if empty)
    #[arg(long, default_value = "", env = "OMT_REG_TOKEN")]
    reg_token: String,

    /// Feishu bot webhook URL
    #[arg(long, default_value = "")]
    feishu_webhook: String,

    /// Feishu OAuth app ID
    #[arg(long, default_value = "")]
    feishu_app_id: String,

    /// Feishu OAuth app secret
    #[arg(long, default_value = "", env = "OMT_FEISHU_APP_SECRET")]
    feishu_app_secret: String,

    /// Feishu OAuth redirect URI
    #[arg(long, default_value = "")]
    feishu_redirect_uri: String,

    /// Feishu allowed user open_id
    #[arg(long, default_value = "")]
    feishu_allowed_user: String,

    /// JWT signing secret (auto-generated if empty)
    #[arg(long, default_value = "", env = "OMT_JWT_SECRET")]
    jwt_secret: String,

    /// Externally-accessible server URL
    #[arg(long, default_value = "")]
    server_url: String,

    /// URL path prefix this server is mounted under (e.g. `/omt-prod`).
    /// Used only for generating absolute URLs — nginx strips it on the way in.
    /// Must start with `/` and must NOT end with `/` (or be empty).
    #[arg(long, default_value = "", env = "SC_URL_PREFIX")]
    url_prefix: String,

    /// TLS certificate file
    #[arg(long)]
    tls_cert: Option<String>,

    /// TLS key file
    #[arg(long)]
    tls_key: Option<String>,

    /// E2E test token (DO NOT use in production)
    #[arg(long, default_value = "", env = "OMT_TEST_TOKEN")]
    test_token: String,

    /// Enable /auth/test endpoint (DO NOT use in production)
    #[arg(long, default_value_t = false)]
    enable_test_auth: bool,

    /// Encryption secret for stored credentials (TOTP, OAuth)
    #[arg(long, default_value = "", env = "OMT_CRYPTO_SECRET")]
    crypto_secret: String,

    /// Inactivity account cleanup (#28): enable the automatic
    /// disable->delete lifecycle for accounts that have not completed a
    /// login in N days. Public-registration instances (public-us) enable
    /// this; private deployments default off.
    #[arg(long, default_value_t = false, env = "OMT_INACTIVITY_ENABLED")]
    inactivity_enabled: bool,

    /// issue #16 W1-03: password-login attempts allowed per IP per 5
    /// minutes, counted whether they succeed or not (the failure-only IP
    /// limit refunds its token on success, so one valid password could keep
    /// the global Argon2 permits busy). Raise it for e2e rigs that log in
    /// hundreds of times from one address.
    #[arg(long, env = "OMT_IP_LOGIN_ATTEMPT_LIMIT", default_value_t = 300)]
    ip_login_attempt_limit: i32,

    /// Days without a COMPLETED login before an account is auto-disabled
    /// (#28). A page kept open does not count — only fresh logins do.
    #[arg(long, default_value_t = 180, env = "OMT_INACTIVITY_DISABLE_DAYS")]
    inactivity_disable_days: u64,

    /// Days an auto-disabled account stays recoverable before the sweep
    /// deletes it with all associated data (#28).
    #[arg(long, default_value_t = 90, env = "OMT_INACTIVITY_DELETE_DAYS")]
    inactivity_delete_days: u64,

    /// Seconds between inactivity sweep passes (#28).
    #[arg(
        long,
        default_value_t = 3600,
        env = "OMT_INACTIVITY_SWEEP_INTERVAL_SECS"
    )]
    inactivity_sweep_interval_secs: u64,

    /// Keep legacy HTML/redirect/install-script surface available
    /// alongside the new JSON OAuth endpoints. Sub-project 1a default =
    /// true; sub-project 1b flips to false; sub-project 1b+1 deletes
    /// the flag and the routes entirely. Pass `--legacy-web-ui=false` to
    /// disable explicitly.
    #[arg(long, default_value_t = true, action = clap::ArgAction::Set, num_args = 0..=1, default_missing_value = "true")]
    legacy_web_ui: bool,

    /// Trust `X-Real-IP` from the reverse proxy for display/log IP capture,
    /// proxy-facing generic read-rate-limit buckets AND login-failure IP
    /// limiting (gitea#24 S7: the previous help text claimed login limiting
    /// used the TCP peer only — every proxy-aware bucket reads the same
    /// header via `net::rate_limit_ip`).
    /// Must be false if omts is directly reachable by untrusted clients.
    /// When true, the fronting proxy MUST overwrite `X-Real-IP` on every
    /// request (`proxy_set_header X-Real-IP $remote_addr;` — add it to any
    /// nginx location that forwards to omts and does not set it yet);
    /// otherwise callers can spoof the header to rotate rate-limit
    /// identities and forge audit/metrics IPs.
    #[arg(long, env = "OMT_TRUST_PROXY", default_value_t = false)]
    trust_proxy: bool,

    /// issue #16 W1-01: bind a system-browser OAuth grant to the network
    /// that performed the exchange. The grant store is keyed by a state the
    /// caller picked up from an anonymous init, so state + poll token alone
    /// cannot prove the poller is the device whose browser signed in; the
    /// exchange seals its network (IPv4 /24, IPv6 /64) into the parked
    /// envelope and a poll from another network gets 403.
    /// `enforce` (default) refuses, `log` only logs the mismatch, `off`
    /// skips the check. The network is the proxy-aware caller address: with
    /// `trust_proxy = false` while omts actually sits behind a reverse
    /// proxy, every exchange and every poll keys as the proxy's own network
    /// and the pin always passes. The check only means something when omts
    /// sees real client addresses — directly reachable, or `trust_proxy =
    /// true` behind a proxy that overwrites `X-Real-IP`.
    #[arg(
        long,
        env = "OMT_OAUTH_POLL_NET_PIN",
        value_enum,
        default_value_t = handler_oauth_json::PollNetPin::Enforce
    )]
    oauth_poll_net_pin: handler_oauth_json::PollNetPin,

    /// Allow old clients to exchange and claim system-browser OAuth in the browser.
    /// Set false to require the initiating shell to redeem the result itself.
    #[arg(
        long,
        env = "OMT_OAUTH_ALLOW_LEGACY_SYSTEM_BROWSER",
        default_value_t = true,
        action = clap::ArgAction::Set
    )]
    oauth_allow_legacy_system_browser: bool,

    /// Comma-separated CIDR allowlist for `/metrics` access.
    /// Empty disables `/metrics` to all remote callers until explicitly set.
    #[arg(long, env = "OMT_METRICS_ALLOW_CIDRS", default_value = "")]
    metrics_allow_cidrs: String,

    /// Max size of a single WebSocket frame in bytes (default 1 MiB)
    #[arg(long, env = "OMT_WS_MAX_FRAME_SIZE", default_value_t = 1024 * 1024)]
    ws_max_frame_size: usize,

    /// Max size of a complete WebSocket message in bytes (default 4 MiB)
    #[arg(long, env = "OMT_WS_MAX_MESSAGE_SIZE", default_value_t = 4 * 1024 * 1024)]
    ws_max_message_size: usize,

    /// Multi-node node identity (#197). Unset = 1 with a WARN — single-node
    /// deployments keep working unchanged. Multi-node deployments MUST pin
    /// it: the node segment `/n<id>/` is part of bookmarkable URLs.
    #[arg(long, env = "OMT_NODE_ID")]
    node_id: Option<u16>,

    /// #208 P2P: UDP bind for the STUN Binding responder, e.g. `0.0.0.0:3478`.
    /// Empty (default) = responder disabled; grants carry an empty STUN hint
    /// (viewers fall back to host-candidates — same-network direct paths).
    /// The relay fallback is gated by the admin relay-allowlist settings —
    /// with relay disabled this responder simply never gets consulted.
    #[arg(long, env = "OMT_STUN_LISTEN", default_value = "")]
    stun_listen: String,

    /// #208 P2P: public `host:port` the responder is reachable on (what
    /// grants hand to endpoints for candidate gathering). Required together
    /// with --stun-listen; distinct ports when nodes share a public IP.
    #[arg(long, env = "OMT_STUN_PUBLIC_ADDR", default_value = "")]
    stun_public_addr: String,

    /// Built-in Tailscale DERP / IP-DERP server (v5.4.0). Enables `/derp` on
    /// the main HTTP router and `/api/v1/p2p/derp-config` + `derp-register`.
    #[arg(long, env = "OMT_DERP_ENABLE", default_value_t = false)]
    derp_enable: bool,

    /// Access policy for built-in DERP: `account` (registered account devices &
    /// authenticated viewers only; default in normal mode), `token` (shared secret),
    /// or `public`. When left unset in `--derp-only` mode, selects `token` if
    /// `--derp-token` is provided, otherwise `public`.
    #[arg(long, env = "OMT_DERP_POLICY", default_value = "")]
    derp_policy: String,

    /// Shared secret required when `--derp-policy=token`.
    #[arg(long, env = "OMT_DERP_TOKEN", default_value = "")]
    derp_token: String,

    /// Optional standalone IP-DERP TLS listener (e.g. `0.0.0.0:3443`) using an
    /// auto-generated self-signed certificate for bare-IP deployments.
    #[arg(long, env = "OMT_DERP_LISTEN", default_value = "")]
    derp_listen: String,

    /// Optional advertised DERP URL (e.g. `https://example.com/omt/derp` or
    /// `https://1.2.3.4:3443/derp`).
    #[arg(long, env = "OMT_DERP_PUBLIC_URL", default_value = "")]
    derp_public_url: String,

    /// Mark advertised DERP endpoint as IP-DERP (self-signed cert / bare IP).
    #[arg(long, env = "OMT_DERP_IP_MODE", default_value_t = false)]
    derp_ip_mode: bool,

    /// Run omts strictly as a DERP + STUN node with ZERO database, login,
    /// OAuth, web UI, or terminal-relay routes exposed. Ideal for public
    /// punch-only servers to eliminate account/login attack surface.
    #[arg(long, env = "OMT_DERP_ONLY", default_value_t = false)]
    derp_only: bool,

    /// Punch-only / signaling-only DERP mode: only allows omtc/omtn P2P
    /// hole-punching signaling (+ tiny auth handshake), rejecting sustained
    /// traffic relay and non-OMTD traffic.
    #[arg(long, env = "OMT_DERP_NO_RELAY", default_value_t = false)]
    derp_no_relay: bool,

    /// Public punch-only node exceptions. One DERP node key and byte rate per line.
    #[arg(long, env = "OMT_DERP_RELAY_ALLOWLIST", requires_all = ["derp_only", "derp_no_relay"])]
    derp_relay_allowlist: Option<std::path::PathBuf>,
}

#[derive(clap::Subcommand, Debug)]
enum Command {
    /// Edit config values directly in the SQLite DB, bypassing the HTTP admin API.
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
}

#[derive(clap::Subcommand, Debug)]
pub enum ConfigAction {
    /// Set a config key to a value, validating per the key's type.
    Set {
        key: String,
        value: String,
        /// MySQL DSN of the target database (prefer the OMT_DB_URL env
        /// binding — the DSN carries the password, #184 P3).
        #[arg(long, env = "OMT_DB_URL")]
        db_url: String,
        #[arg(long, default_value_t = false)]
        dry_run: bool,
    },
}

fn parse_metrics_allow_cidrs(raw: &str) -> Result<Vec<ipnet::IpNet>, String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|cidr| {
            cidr.parse::<ipnet::IpNet>()
                .map_err(|e| format!("invalid metrics allowlist CIDR {:?}: {}", cidr, e))
        })
        .collect()
}

#[tokio::main]
async fn main() {
    // Install rustls crypto provider before any TLS usage
    rustls::crypto::ring::default_provider()
        .install_default()
        .expect("Failed to install rustls crypto provider");

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();

    match cli.command {
        Some(Command::Config { action }) => std::process::exit(config_cli::run(action).await),
        None => {}
    }

    // Fast-path: `--derp-only` runs a minimal DERP + STUN server with ZERO
    // database, login, OAuth, user account, or terminal-relay endpoints exposed.
    if cli.serve.derp_only {
        let url_prefix = cli.serve.url_prefix.clone();
        if !url_prefix.is_empty() && (!url_prefix.starts_with('/') || url_prefix.ends_with('/')) {
            eprintln!(
                "ERROR: url_prefix must start with '/' and not end with '/' (got {:?})",
                url_prefix
            );
            std::process::exit(2);
        }
        run_derp_only_server(&cli.serve, &url_prefix).await;
        return;
    }

    // OAuth providers are admin-page configuration (oauth_providers table).
    // The --feishu-* flags below only matter for first-boot provisioning on
    // an empty database; a normal start needs none of them.
    if cli.serve.feishu_app_id.is_empty()
        || cli.serve.feishu_app_secret.is_empty()
        || cli.serve.feishu_redirect_uri.is_empty()
        || cli.serve.feishu_allowed_user.is_empty()
    {
        tracing::info!(
            "Feishu bootstrap flags not set — configure OAuth providers in the admin page (Settings → OAuth)"
        );
    }

    // Open database
    if cli.serve.db_url.is_empty() {
        eprintln!(
            "ERROR: --db-url (or OMT_DB_URL) is required, e.g. mysql://user:pass@host:3306/omts"
        );
        std::process::exit(2);
    }
    let store = Arc::new(
        omts_storage::Store::connect(&cli.serve.db_url)
            .await
            .expect("failed to connect database"),
    );

    // Resolve JWT secret
    let jwt_secret = if cli.serve.jwt_secret.is_empty() {
        let persisted = store.get_config("jwt_secret").await.unwrap_or_default();
        if persisted.is_empty() {
            use rand::Rng;
            let mut buf = [0u8; 32];
            rand::rng().fill_bytes(&mut buf);
            let generated = hex::encode(buf);
            let _ = store.set_config("jwt_secret", &generated).await;
            tracing::info!("Generated and persisted JWT secret");
            generated
        } else {
            persisted
        }
    } else {
        cli.serve.jwt_secret.clone()
    };

    // Feishu webhook
    if !cli.serve.feishu_webhook.is_empty() {
        let _ = store
            .set_config("feishu_webhook_url", &cli.serve.feishu_webhook)
            .await;
    }
    let webhook_url = store
        .get_config("feishu_webhook_url")
        .await
        .unwrap_or_default();

    let use_tls = cli.serve.tls_cert.is_some() && cli.serve.tls_key.is_some();

    let server_url = if cli.serve.server_url.is_empty() {
        let scheme = if use_tls { "https" } else { "http" };
        format!("{}://localhost{}", scheme, cli.serve.listen)
    } else {
        cli.serve.server_url.clone()
    };

    // Validate url_prefix (empty or starts with '/' and doesn't end with '/')
    let url_prefix = cli.serve.url_prefix.clone();
    if !url_prefix.is_empty() {
        if !url_prefix.starts_with('/') {
            eprintln!(
                "ERROR: url_prefix must start with '/' (got {:?})",
                url_prefix
            );
            std::process::exit(2);
        }
        if url_prefix.ends_with('/') {
            eprintln!(
                "ERROR: url_prefix must not end with '/' (got {:?})",
                url_prefix
            );
            std::process::exit(2);
        }
    }

    if let Err(err) = validate_test_auth_config(
        cli.serve.enable_test_auth,
        &cli.serve.test_token,
        std::env::var("OMT_ENV_ROLE").ok().as_deref(),
    ) {
        eprintln!("ERROR: {err}");
        std::process::exit(2);
    }

    if let Err(err) =
        validate_listen_security(&cli.serve.listen, use_tls, cli.serve.allow_plaintext_listen)
    {
        eprintln!("ERROR: {err}");
        std::process::exit(2);
    }

    let test_token = if cli.serve.enable_test_auth && !cli.serve.test_token.is_empty() {
        tracing::warn!("test auth endpoint enabled -- do not use in production");
        cli.serve.test_token.clone()
    } else {
        String::new()
    };

    let https_frontend = server_url.starts_with("https://");
    if !https_frontend {
        // issue #16 B1-05: the __Host- session cookie needs Secure, which a
        // plain-http origin cannot set — the browser would drop it and
        // nobody could log in. Say once, at startup, what that costs.
        tracing::warn!(
            "https_frontend is off (server_url is not https): the session cookie keeps its legacy name `jwt_token` with a url_prefix-scoped path. On a plain-http deployment a sibling subdomain of the same registrable domain can plant a same-name cookie; serving omts over https switches the session cookie to `__Host-jwt_token`, which browsers refuse from any other subdomain"
        );
    }
    let metrics_allow_cidrs = match parse_metrics_allow_cidrs(&cli.serve.metrics_allow_cidrs) {
        Ok(cidrs) => cidrs,
        Err(err) => {
            eprintln!("ERROR: {err}");
            std::process::exit(2);
        }
    };
    let config = ServerConfig {
        listen_addr: cli.serve.listen.clone(),
        tls: use_tls,
        tls_cert: cli.serve.tls_cert.clone(),
        tls_key: cli.serve.tls_key.clone(),
        server_url,
        url_prefix,
        https_frontend,
        test_token,
        legacy_web_ui: cli.serve.legacy_web_ui,
        ws_max_frame_size: cli.serve.ws_max_frame_size,
        ws_max_message_size: cli.serve.ws_max_message_size,
        inactivity: crate::inactivity::InactivityConfig {
            enabled: cli.serve.inactivity_enabled,
            disable_days: cli.serve.inactivity_disable_days,
            delete_days: cli.serve.inactivity_delete_days,
            sweep_interval_secs: cli
                .serve
                .inactivity_sweep_interval_secs
                .clamp(60, 24 * 3600),
        },
    };

    // Set up crypto service: CLI/OMT env takes precedence, then legacy SC env used
    // by existing deploys, then DB config table (legacy Go migration).
    let crypto_secret = resolve_crypto_secret(
        &cli.serve.crypto_secret,
        std::env::var("SC_CRYPTO_SECRET").ok().as_deref(),
        store.get_config("crypto_secret").await.ok(),
    );
    let crypto = if !crypto_secret.is_empty() {
        // Per-deployment salt for the Argon2id key derivation. Stored once in
        // the `config` table on first start so the derived key stays stable
        // across restarts. Without persistence, every restart would produce a
        // fresh key and existing v1 ciphertexts (OAuth app secrets, TOTP
        // seeds) would become unreadable.
        let salt = match resolve_or_create_kdf_salt(&store).await {
            Ok(s) => s,
            Err(e) => {
                eprintln!("ERROR: {e}");
                std::process::exit(2);
            }
        };
        match omt_common::crypto::CryptoService::new(&crypto_secret, &salt) {
            Ok(cs) => Some(cs),
            Err(e) => {
                eprintln!("ERROR: failed to derive crypto key: {e}");
                std::process::exit(2);
            }
        }
    } else {
        None
    };

    // Bootstrap: create admin user and migrate legacy config on first run
    run_migration(
        &store,
        crypto.as_ref(),
        &cli.serve.feishu_app_id,
        &cli.serve.feishu_app_secret,
        &cli.serve.feishu_redirect_uri,
        &cli.serve.feishu_allowed_user,
        &cli.serve.bootstrap_password_dir,
    )
    .await;

    // One-shot callback migration: move only recognized legacy omts callback
    // routes to the trusted static callback page. Custom administrator-owned
    // callback URLs are preserved.
    if !store
        .has_migration("trusted_oauth_callback_v2")
        .await
        .unwrap_or(false)
    {
        match migrate_legacy_oauth_callbacks(&store, &config.server_url, &config.url_prefix).await {
            Ok(n) => {
                tracing::info!("trusted_oauth_callback_v2: rewrote {n} OAuth provider(s)");
                let _ = store.mark_migration("trusted_oauth_callback_v2").await;
            }
            Err(e) => {
                tracing::warn!("trusted_oauth_callback_v2: migrate failed: {e}");
            }
        }
    }

    // One-shot P2P relay-policy migration: the retired global allowlist
    // (p2p_relay_mode=allowlist + p2p_relay_allowlist) becomes per-user
    // deny flags on the users row. The ledger check, backfill and mark run
    // under a named lock in one transaction (see
    // Store::migrate_p2p_relay_allowlist). A FAILURE here must not start
    // the server: the deny backfill would be missing, silently loosening
    // relay access — fail closed instead, like the STUN config check.
    match store.migrate_p2p_relay_allowlist().await {
        Ok((true, _)) => {
            tracing::info!("p2p_relay_allowlist_to_users: already applied");
        }
        Ok((false, n)) => {
            tracing::info!("p2p_relay_allowlist_to_users: denied {n} user(s)");
        }
        Err(e) => {
            eprintln!("ERROR: p2p_relay_allowlist_to_users migration failed: {e}");
            std::process::exit(2);
        }
    }

    // Multi-node registration (#197): default node_id 1 keeps single-node
    // deployments unchanged (WARN only); multi-node pins --node-id because
    // the /n<id>/ sub-path is part of bookmarkable URLs.
    let node_id = match cli.serve.node_id {
        Some(0) => {
            eprintln!("--node-id must be >= 1 (0 would mint unroutable /n0/ URLs)");
            std::process::exit(2);
        }
        None => {
            tracing::warn!(
                "--node-id not set; defaulting to node 1 (single-node deployment — \
                 pin --node-id when running multiple nodes)"
            );
            1
        }
        Some(id) => id,
    };
    let hub = ws_relay::RelayHub::new_arc_for_node(node_id);

    // #208 P2P STUN responder: dedicated blocking thread, never on the
    // tokio runtime. A configured listen without a public addr (or vice
    // versa) is a config error — half a pair means the operator believes
    // STUN works while grants would carry a wrong/empty hint, which is
    // worse than aborting startup.
    if !cli.serve.stun_listen.is_empty() || !cli.serve.stun_public_addr.is_empty() {
        if cli.serve.stun_listen.is_empty() || cli.serve.stun_public_addr.is_empty() {
            eprintln!(
                "--stun-listen and --stun-public-addr must be set together \
                 (got listen={:?}, public_addr={:?})",
                cli.serve.stun_listen, cli.serve.stun_public_addr
            );
            std::process::exit(2);
        }
        let listen: std::net::SocketAddr = match cli.serve.stun_listen.parse() {
            Ok(addr) => addr,
            Err(e) => {
                eprintln!("invalid --stun-listen {:?}: {}", cli.serve.stun_listen, e);
                std::process::exit(2);
            }
        };
        if let Err(e) = stun::spawn(stun::StunConfig { listen }) {
            eprintln!("STUN responder failed to bind {}: {}", listen, e);
            std::process::exit(2);
        }
        hub.stun_public_addr
            .set(cli.serve.stun_public_addr.clone())
            .expect("stun_public_addr set once at startup");
        tracing::info!(
            "p2p STUN: listening {} (public {})",
            listen,
            cli.serve.stun_public_addr
        );
    }

    let hostname = std::env::var("HOSTNAME").unwrap_or_default();
    let boot_epoch = store
        .register_node(
            node_id,
            &hostname,
            &cli.serve.listen,
            omt_common::version::PROJECT,
        )
        .await
        .unwrap_or_else(|e| panic!("node registry registration failed: {e}"));
    tracing::info!(
        "node registered: node_id={} boot_epoch={} version={}",
        node_id,
        boot_epoch,
        omt_common::version::PROJECT
    );

    notify::init_registry()
        .expect("template registry must load — check templates/feishu/ signatures");

    let derp_listen_addr: Option<std::net::SocketAddr> = if cli.serve.derp_listen.trim().is_empty() {
        None
    } else {
        Some(cli.serve.derp_listen.trim().parse().unwrap_or_else(|e| {
            eprintln!("invalid --derp-listen {:?}: {}", cli.serve.derp_listen, e);
            std::process::exit(1);
        }))
    };
    let derp_enabled = cli.serve.derp_enable
        || derp_listen_addr.is_some()
        || !cli.serve.derp_public_url.trim().is_empty();
    let derp_policy = derp_server::DerpAccessPolicy::parse(&cli.serve.derp_policy)
        .unwrap_or_else(|e| {
            eprintln!("{e}");
            std::process::exit(1);
        });
    let stun_port = cli
        .serve
        .stun_public_addr
        .rsplit_once(':')
        .and_then(|(_, p)| p.parse::<u16>().ok())
        .unwrap_or(0);
    let derp_cert_dir = std::env::var("OMT_DERP_CERT_DIR")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(std::path::PathBuf::from)
                .map(|h| h.join(".config").join("oh-my-term").join("derp"))
        });
    if derp_enabled && derp_listen_addr.is_some() && derp_cert_dir.is_none() {
        eprintln!(
            "DERP server config error: --derp-listen requires a persistent certificate directory (set OMT_DERP_CERT_DIR or HOME)"
        );
        std::process::exit(1);
    }
    let derp_hub = derp_server::DerpHub::new(derp_server::DerpServerConfig {
        enabled: derp_enabled,
        policy: derp_policy,
        token: if cli.serve.derp_token.trim().is_empty() {
            None
        } else {
            Some(cli.serve.derp_token.trim().to_string())
        },
        listen: derp_listen_addr,
        public_url: if cli.serve.derp_public_url.trim().is_empty() {
            None
        } else {
            Some(cli.serve.derp_public_url.trim().to_string())
        },
        // Keep `ip_derp` strictly independent of `--derp-listen` so an explicit
        // CA-signed HTTPS `--derp-public-url` is never mislabeled as IP-DERP or
        // stamped with the standalone listener's self-signed pin.
        ip_derp: cli.serve.derp_ip_mode,
        stun_port,
        cert_dir: derp_cert_dir,
        no_relay: cli.serve.derp_no_relay,
        ..Default::default()
    })
    .unwrap_or_else(|e| {
        eprintln!("DERP server config error: {e}");
        std::process::exit(1);
    });
    derp_hub.attach_store(store.clone());
    if derp_hub.is_enabled() {
        if let Err(e) = derp_hub.clone().spawn_standalone_listener().await {
            eprintln!("DERP server startup failed: {e}");
            std::process::exit(1);
        }
        tracing::info!(
            policy = derp_hub.config.policy.as_str(),
            ip_derp = derp_hub.config.ip_derp,
            stun_port = derp_hub.config.stun_port,
            "built-in DERP server enabled"
        );
    }

    let state = Arc::new(AppState {
        store: store.clone(),
        config,
        notifier: notify::Notifier::new(&webhook_url),
        write_limit: ratelimit::RateLimiter::new("write", 60, Duration::from_secs(60)),
        read_limit: ratelimit::RateLimiter::new("read", 30, Duration::from_secs(60)),
        // Dedicated per-user bucket for /ws/device/{device_id}: multi-client
        // catalog refreshes + session RPCs behind one NAT IP easily exceed the
        // 30/min per-IP read_limit and would otherwise 429 session creation.
        device_ws_limit: ratelimit::RateLimiter::new("device-ws", 300, Duration::from_secs(60)),
        // 4.2.32 audit F-3 slow batch: per-account budget moved to MySQL
        // (shared across nodes, survives restarts; DB failure = fail closed).
        login_budget: server::LoginBudgetConfig {
            capacity: 5,
            window: Duration::from_secs(900),
        },
        ip_login_limit: ratelimit::RateLimiter::new("ip-login", 20, Duration::from_secs(900)),
        // 300 / 5 min ≈ a sustained 1 req/s per IP, about 1.4% of one
        // node's Argon2 capacity (issue #16 W1-03). Floored at 1 so a
        // misconfigured 0 cannot lock every password login out.
        ip_login_attempt_limit: ratelimit::RateLimiter::new(
            "ip-login-attempt",
            cli.serve.ip_login_attempt_limit.max(1),
            Duration::from_secs(300),
        ),
        password_budget: std::sync::Arc::new(tokio::sync::Semaphore::const_new(
            auth::PASSWORD_WORK_CONCURRENCY,
        )),
        oauth_public_limit: ratelimit::RateLimiter::new(
            "oauth-public",
            10,
            Duration::from_secs(60),
        ),
        // Poll cadence is ~40/min per waiting shell; 240/min/IP keeps several
        // concurrent shells (shared NAT) polling without letting one IP hammer
        // the endpoint endlessly (codex r1 P1-2).
        oauth_poll_limit: ratelimit::RateLimiter::new("oauth-poll", 240, Duration::from_secs(60)),
        bootstrap_token_limit: ratelimit::RateLimiter::new(
            "bootstrap-token",
            60,
            Duration::from_secs(60),
        ),
        auth_fail_limit: ratelimit::RateLimiter::new("auth-fail", 30, Duration::from_secs(60)),
        // issue #16 W1-04: credential-less / bad-signature requests only.
        // A signed-but-revoked token is answered from auth_reject_cache
        // (per token, 60s) instead of an IP bucket.
        auth_garbage_limit: ratelimit::RateLimiter::new(
            "auth-garbage",
            300,
            Duration::from_secs(60),
        ),
        auth_reject_cache: auth_reject_cache::AuthRejectCache::new(),
        jwt_user_lookups: std::sync::atomic::AtomicU64::new(0),
        hub,
        derp_hub,
        feishu: feishu::FeishuConfig {
            app_id: cli.serve.feishu_app_id,
            app_secret: cli.serve.feishu_app_secret,
            redirect_uri: cli.serve.feishu_redirect_uri,
            allowed_user: cli.serve.feishu_allowed_user,
            base_url: None,
        },
        jwt: jwt::JwtConfig {
            secret: jwt_secret.into_bytes(),
            ttl: Duration::from_secs(7 * 24 * 3600),
        },
        crypto,
        start_time: Instant::now(),
        recent_logs: log_ring_buffer::LogRingBuffer::new(100),
        remote_debug: Arc::new(remote_debug::RemoteDebugHub::new(Duration::from_secs(600))),
        e2e_lease: Arc::new(e2e_lease::E2eLeaseStore::new(
            store.as_ref().clone(),
            Duration::from_secs(1800),
        )),
        login_tickets: std::sync::Arc::new(login_tickets::LoginTicketStore::new(
            store.as_ref().clone(),
            Duration::from_secs(300),
        )),
        oauth_link_state: Arc::new(oauth_link_state::OAuthLinkStateStore::new(
            store.as_ref().clone(),
            "link",
            Duration::from_secs(600),
        )),
        oauth_init_state_store: Arc::new(crate::oauth_link_state::OAuthLinkStateStore::new(
            store.as_ref().clone(),
            "init",
            // The state nonce must outlive a REAL first-time device sign-in:
            // account chooser + password/2FA + consent inside the system
            // sheet routinely exceeds 5 minutes (TestFlight 3.86.27 field
            // report — the 300s TTL expired mid-login and every exchange
            // died with "state invalid or expired"). Matches the shell-side
            // poll window in omta's _runSystemBrowserOAuth.
            std::time::Duration::from_secs(1800),
        )),
        oauth_native_app_state: Arc::new(crate::oauth_link_state::OAuthLinkStateStore::new(
            store.as_ref().clone(),
            "native-app",
            std::time::Duration::from_secs(1800),
        )),
        oauth_poll_grant: Arc::new(crate::oauth_link_state::OAuthLinkStateStore::new(
            store.as_ref().clone(),
            "oauth-poll-jwt",
            // Consumption ledger: TTL >= 2x the client claim window (docs/
            // mistakes.md wire-credential checklist). The parked grant must
            // survive a claimant that was slow to start polling.
            std::time::Duration::from_secs(3600),
        )),
        oauth_link_ticket_state: Arc::new(crate::oauth_link_state::OAuthLinkStateStore::new(
            store.as_ref().clone(),
            "link_ticket",
            // Long enough to cover a full sign-up (form + password manager
            // fumbling), short enough that an abandoned ticket dies fast.
            std::time::Duration::from_secs(600),
        )),
        oauth_reauth_grant_set_password: Arc::new(
            crate::oauth_link_state::OAuthLinkStateStore::new(
                store.as_ref().clone(),
                "reauth-grant-set-password",
                // One-shot grant, consumed by the follow-up sensitive operation
                // within the same settings page flow (#215-3).
                std::time::Duration::from_secs(600),
            ),
        ),
        oauth_reauth_grant_account_delete: Arc::new(
            crate::oauth_link_state::OAuthLinkStateStore::new(
                store.as_ref().clone(),
                "reauth-grant-account-delete",
                std::time::Duration::from_secs(600),
            ),
        ),
        account_confirm_budget: crate::handler_account::ConfirmationBudget::new(),
        trust_proxy: cli.serve.trust_proxy,
        oauth_poll_net_pin: cli.serve.oauth_poll_net_pin,
        oauth_allow_legacy_system_browser: cli.serve.oauth_allow_legacy_system_browser,
        metrics_allow_cidrs,
        node_id,
        boot_epoch,
        draining: std::sync::atomic::AtomicBool::new(false),
    });

    // Spawn periodic rate limiter cleanup
    {
        let state_cleanup = state.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(120));
            loop {
                interval.tick().await;
                state_cleanup.write_limit.cleanup();
                state_cleanup.read_limit.cleanup();
                state_cleanup.device_ws_limit.cleanup();
                state_cleanup.ip_login_limit.cleanup();
                state_cleanup.ip_login_attempt_limit.cleanup();
                state_cleanup.oauth_public_limit.cleanup();
                state_cleanup.oauth_poll_limit.cleanup();
                state_cleanup.bootstrap_token_limit.cleanup();
                state_cleanup.auth_fail_limit.cleanup();
                state_cleanup.auth_garbage_limit.cleanup();
                state_cleanup.auth_reject_cache.cleanup();
                state_cleanup.account_confirm_budget.cleanup();
                // Orphan rows from deletion+in-flight-write races (#215-3);
                // piggyback on the same cadence as the other hygiene sweeps.
                if let Err(e) = state_cleanup.store.sweep_orphan_user_data().await {
                    tracing::warn!("orphan user data sweep: {e}");
                }
                // Fully-refilled idle login-budget rows (F-3 slow batch):
                // a row quiet for a full window is back at capacity, so
                // dropping it changes nothing.
                if let Err(e) = state_cleanup.store.sweep_stale_login_budgets().await {
                    tracing::warn!("login budget sweep: {e}");
                }
                // Bounded aggregate signal replacing the in-memory
                // limiter's per-sweep denial line: how many accounts are
                // currently budget-drained.
                match state_cleanup.store.count_locked_out_login_budgets().await {
                    Ok(n) if n > 0 => {
                        tracing::warn!("login budget: {n} account(s) currently rate-limited")
                    }
                    Ok(_) => {}
                    Err(e) => tracing::warn!("login budget lockout count: {e}"),
                }
                state_cleanup.e2e_lease.cleanup().await;
                state_cleanup.remote_debug.prune_attach_failures();
                let _ = state_cleanup
                    .store
                    .cleanup_expired_registration_tokens()
                    .await;
                // oauth_states / login_tickets TTL sweeps run on the
                // multi-node heartbeat tick (rotated, one table per tick).
            }
        });
    }

    // Inactivity account cleanup (#28): disable->delete lifecycle for
    // accounts whose last completed login is too old. No-op unless
    // OMT_INACTIVITY_ENABLED is set.
    crate::inactivity::spawn_sweep(state.clone());

    // Keep node liveness independent of authorization/TTL maintenance.
    {
        let hb_state = state.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(node_tick::HEARTBEAT_INTERVAL);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                interval.tick().await;
                node_tick::run_heartbeat_tick(&hb_state).await;
            }
        });
        let maintenance_state = state.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(node_tick::HEARTBEAT_INTERVAL);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut sweep_slot: u32 = 0;
            let mut last_config_version = 0;
            loop {
                interval.tick().await;
                node_tick::run_maintenance_tick(
                    &maintenance_state,
                    &mut sweep_slot,
                    &mut last_config_version,
                )
                .await;
            }
        });
    }

    let app = server::create_router(state.clone());

    // Parse listen address
    let listen_addr = if cli.serve.listen.starts_with(':') {
        format!("0.0.0.0{}", cli.serve.listen)
    } else {
        cli.serve.listen.clone()
    };

    tracing::info!("Oh My Term listening on {}", listen_addr);

    // Graceful shutdown signal: ctrl_c + SIGTERM
    let shutdown_state = state.clone();
    let shutdown_signal = async move {
        let ctrl_c = tokio::signal::ctrl_c();
        #[cfg(unix)]
        let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to install SIGTERM handler");
        #[cfg(unix)]
        {
            tokio::select! {
                _ = ctrl_c => {},
                _ = sigterm.recv() => {},
            }
        }
        #[cfg(not(unix))]
        {
            ctrl_c.await.expect("failed to install ctrl+c handler");
        }
        tracing::info!("Shutting down...");
        // Drain while the listener is still up: hint devices away with
        // reconnect_hint + moved so a rolling restart is connection-invisible.
        node_tick::drain_node(&shutdown_state, false).await;
    };

    if use_tls {
        let cert_path = cli.serve.tls_cert.as_ref().expect("tls_cert required");
        let key_path = cli.serve.tls_key.as_ref().expect("tls_key required");
        let rustls_config =
            axum_server::tls_rustls::RustlsConfig::from_pem_file(cert_path, key_path)
                .await
                .expect("failed to load TLS cert/key");
        let addr: std::net::SocketAddr = listen_addr.parse().expect("invalid listen address");
        let handle = axum_server::Handle::new();
        let handle_shutdown = handle.clone();
        tokio::spawn(async move {
            shutdown_signal.await;
            handle_shutdown.graceful_shutdown(Some(Duration::from_secs(10)));
        });
        tracing::info!("TLS enabled");
        axum_server::bind_rustls(addr, rustls_config)
            .map(|tls| tls.acceptor(axum_server::accept::NoDelayAcceptor))
            .handle(handle)
            .serve(app.into_make_service_with_connect_info::<std::net::SocketAddr>())
            .await
            .expect("server error");
    } else {
        let listener = tokio::net::TcpListener::bind(&listen_addr)
            .await
            .expect("failed to bind");
        axum::serve(
            listener.tap_io(enable_nodelay),
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .with_graceful_shutdown(shutdown_signal)
        .await
        .expect("server error");
    }
}

fn enable_nodelay(stream: &mut tokio::net::TcpStream) {
    if let Err(error) = stream.set_nodelay(true) {
        tracing::warn!(%error, "cannot enable TCP_NODELAY");
    }
}

/// Minimal DERP + STUN-only server (`omts --derp-only`): mounts ZERO login,
/// OAuth, user account, web UI, or terminal-relay routes and needs no database.
async fn run_derp_only_server(serve: &ServeArgs, url_prefix: &str) {
    let use_tls = serve.tls_cert.is_some() && serve.tls_key.is_some();
    if let Err(err) = validate_listen_security(&serve.listen, use_tls, serve.allow_plaintext_listen)
    {
        eprintln!("ERROR: {err}");
        std::process::exit(2);
    }

    if !serve.stun_listen.is_empty() {
        let listen: std::net::SocketAddr = match serve.stun_listen.parse() {
            Ok(addr) => addr,
            Err(e) => {
                eprintln!("invalid --stun-listen {:?}: {}", serve.stun_listen, e);
                std::process::exit(2);
            }
        };
        if let Err(e) = stun::spawn(stun::StunConfig { listen }) {
            eprintln!("STUN responder failed to bind {}: {}", listen, e);
            std::process::exit(2);
        }
        tracing::info!("DERP-only STUN responder listening on {listen}");
    }

    let derp_listen_addr: Option<std::net::SocketAddr> = if serve.derp_listen.trim().is_empty() {
        None
    } else {
        Some(serve.derp_listen.trim().parse().unwrap_or_else(|e| {
            eprintln!("invalid --derp-listen {:?}: {}", serve.derp_listen, e);
            std::process::exit(1);
        }))
    };

    // In `--derp-only` mode there is no database/account store: explicitly passing
    // `--derp-policy=account` must fail closed instead of silently opening as public.
    let raw_policy = serve.derp_policy.trim();
    let effective_policy = if raw_policy.is_empty() {
        if !serve.derp_token.trim().is_empty() {
            derp_server::DerpAccessPolicy::Token
        } else {
            derp_server::DerpAccessPolicy::Public
        }
    } else {
        let parsed = derp_server::DerpAccessPolicy::parse(raw_policy).unwrap_or_else(|e| {
            eprintln!("{e}");
            std::process::exit(2);
        });
        if parsed == derp_server::DerpAccessPolicy::Account {
            eprintln!(
                "Error: --derp-policy=account cannot be used with --derp-only (no account database); specify --derp-policy=token (with --derp-token) or --derp-policy=public"
            );
            std::process::exit(2);
        }
        parsed
    };

    let stun_port = serve
        .stun_public_addr
        .rsplit_once(':')
        .and_then(|(_, p)| p.parse::<u16>().ok())
        .or_else(|| {
            serve
                .stun_listen
                .rsplit_once(':')
                .and_then(|(_, p)| p.parse::<u16>().ok())
        })
        .unwrap_or(0);
    let derp_cert_dir = std::env::var("OMT_DERP_CERT_DIR")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(std::path::PathBuf::from)
                .map(|h| h.join(".config").join("oh-my-term").join("derp"))
        });

    let derp_hub = derp_server::DerpHub::new(derp_server::DerpServerConfig {
        enabled: true,
        policy: effective_policy,
        token: if serve.derp_token.trim().is_empty() {
            None
        } else {
            Some(serve.derp_token.trim().to_string())
        },
        listen: derp_listen_addr,
        public_url: if serve.derp_public_url.trim().is_empty() {
            None
        } else {
            Some(serve.derp_public_url.trim().to_string())
        },
        ip_derp: serve.derp_ip_mode,
        stun_port,
        cert_dir: derp_cert_dir,
        no_relay: serve.derp_no_relay,
        ..Default::default()
    })
    .unwrap_or_else(|e| {
        eprintln!("DERP server config error: {e}");
        std::process::exit(1);
    });

    if let Some(path) = &serve.derp_relay_allowlist {
        if !serve.derp_no_relay || effective_policy != derp_server::DerpAccessPolicy::Public {
            eprintln!("--derp-relay-allowlist requires public punch-only mode");
            std::process::exit(2);
        }
        derp_hub.watch_relay_allowlist(path.clone());
    }

    if let Err(e) = derp_hub.clone().spawn_standalone_listener().await {
        eprintln!("DERP standalone listener failed: {e}");
        std::process::exit(1);
    }

    let trust_proxy = serve.trust_proxy;
    let hub_for_upgrade = derp_hub.clone();
    let hub_for_probe = derp_hub.clone();
    let mut inner = axum::Router::new()
        .route(
            "/derp",
            axum::routing::get(move |req: axum::extract::Request| {
                let hub = hub_for_upgrade.clone();
                async move { derp_server::handle_derp_upgrade_for_hub(hub, trust_proxy, req).await }
            }),
        )
        .route(
            "/derp/probe",
            axum::routing::get(move || {
                let hub = hub_for_probe.clone();
                async move { derp_server::handle_derp_probe_for_hub(&hub) }
            }),
        )
        .route("/healthz", axum::routing::get(|| async { "ok" }));

    if !url_prefix.is_empty() {
        let prefix = url_prefix.to_string();
        let hub_u2 = derp_hub.clone();
        let hub_p2 = derp_hub.clone();
        inner = inner
            .route(
                &format!("{prefix}/derp"),
                axum::routing::get(move |req: axum::extract::Request| {
                    let hub = hub_u2.clone();
                    async move {
                        derp_server::handle_derp_upgrade_for_hub(hub, trust_proxy, req).await
                    }
                }),
            )
            .route(
                &format!("{prefix}/derp/probe"),
                axum::routing::get(move || {
                    let hub = hub_p2.clone();
                    async move { derp_server::handle_derp_probe_for_hub(&hub) }
                }),
            );
    }

    tracing::info!(
        listen = %serve.listen,
        policy = derp_hub.config.policy.as_str(),
        no_relay = derp_hub.config.no_relay,
        stun_port = derp_hub.config.stun_port,
        "omts running in DERP-only mode (no DB, no login/web routes)"
    );

    let shutdown_signal = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    let listen_addr = serve.listen.clone();
    if let (Some(cert_path), Some(key_path)) = (serve.tls_cert.as_deref(), serve.tls_key.as_deref())
    {
        let tls_config = axum_server::tls_rustls::RustlsConfig::from_pem_file(cert_path, key_path)
            .await
            .expect("failed to load TLS cert/key");
        let addr: std::net::SocketAddr = listen_addr.parse().expect("invalid listen address");
        axum_server::bind_rustls(addr, tls_config)
            .map(|tls| tls.acceptor(axum_server::accept::NoDelayAcceptor))
            .serve(inner.into_make_service_with_connect_info::<std::net::SocketAddr>())
            .await
            .expect("DERP-only TLS server error");
    } else {
        let listener = tokio::net::TcpListener::bind(&listen_addr)
            .await
            .expect("failed to bind DERP-only listener");
        axum::serve(
            listener.tap_io(enable_nodelay),
            inner.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .with_graceful_shutdown(shutdown_signal)
        .await
        .expect("DERP-only server error");
    }
}

#[cfg(test)]
mod tests {
    use super::{
        migrate_legacy_oauth_callbacks, resolve_crypto_secret, validate_listen_security,
        validate_test_auth_config,
    };

    fn oauth_provider(id: &str, callback: &str) -> omt_common::models::OAuthProvider {
        let now = chrono::Utc::now();
        omt_common::models::OAuthProvider {
            id: id.to_string(),
            display_name: id.to_string(),
            provider_type: id.to_string(),
            app_id: "app-id".to_string(),
            app_secret_encrypted: "secret".to_string(),
            redirect_uri: callback.to_string(),
            redirect_uris: omt_common::models::OAuthRedirectUris::from_legacy(callback),
            native_callback_supported: false,
            native_callback_registered: false,
            enabled: true,
            config_json: "{}".to_string(),
            native_scope_confirmed: false,
            created_at: now,
            updated_at: now,
        }
    }

    #[tokio::test]
    async fn trusted_callback_migration_rewrites_only_recognized_legacy_omts_routes() {
        let (store, _db) = omts_storage::test_support::test_store().await;
        store
            .create_oauth_provider(&oauth_provider(
                "feishu",
                "https://app.example/omt/auth/callback",
            ))
            .await
            .unwrap();
        store
            .create_oauth_provider(&oauth_provider(
                "github-main",
                "https://app.example/omt/auth/oauth/callback/github-main",
            ))
            .await
            .unwrap();
        store
            .create_oauth_provider(&oauth_provider(
                "legacy-static",
                "https://app.example/omt/oauth-callback/browser/legacy-static",
            ))
            .await
            .unwrap();
        store
            .create_oauth_provider(&oauth_provider(
                "custom",
                "https://trusted-callback.example/oauth/return",
            ))
            .await
            .unwrap();

        let changed = migrate_legacy_oauth_callbacks(&store, "https://app.example", "/omt")
            .await
            .expect("migration succeeds");
        assert_eq!(changed, 3);

        for id in ["feishu", "github-main", "legacy-static"] {
            let provider = store.get_oauth_provider(id).await.unwrap();
            let canonical = format!("https://app.example/omt/oauth-callback/{id}");
            assert_eq!(provider.redirect_uri, canonical);
            assert_eq!(provider.redirect_uris.browser, vec![canonical.clone()]);
            assert_eq!(provider.redirect_uris.desktop, vec![canonical.clone()]);
            assert_eq!(provider.redirect_uris.android, vec![canonical]);
        }

        let custom = store.get_oauth_provider("custom").await.unwrap();
        assert_eq!(
            custom.redirect_uris.browser,
            vec!["https://trusted-callback.example/oauth/return".to_string()]
        );
    }

    #[tokio::test]
    async fn trusted_callback_migration_is_idempotent() {
        let (store, _db) = omts_storage::test_support::test_store().await;
        store
            .create_oauth_provider(&oauth_provider(
                "github",
                "https://app.example/omt/auth/oauth/callback/github",
            ))
            .await
            .unwrap();

        assert_eq!(
            migrate_legacy_oauth_callbacks(&store, "https://app.example/", "/omt")
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            migrate_legacy_oauth_callbacks(&store, "https://app.example/", "/omt")
                .await
                .unwrap(),
            0
        );
    }

    #[test]
    fn listen_loopback_allowed_without_tls() {
        validate_listen_security("127.0.0.1:8443", false, false).unwrap();
        validate_listen_security("[::1]:8443", false, false).unwrap();
        validate_listen_security("localhost:8443", false, false).unwrap();
    }

    #[test]
    fn listen_wildcard_without_tls_rejected() {
        let err = validate_listen_security("0.0.0.0:8443", false, false).unwrap_err();
        assert!(err.contains("--allow-plaintext-listen"), "msg: {err}");
        let err = validate_listen_security(":8443", false, false).unwrap_err();
        assert!(err.contains("non-loopback"), "msg: {err}");
        validate_listen_security("192.0.2.1:8443", false, false).unwrap_err();
    }

    #[test]
    fn listen_empty_string_is_not_loopback() {
        // Empty string parses as host="" with no IP and is not the literal
        // "localhost". Reject early so the user gets the listen-security
        // error message, not a downstream bind error.
        let err = validate_listen_security("", false, false).unwrap_err();
        assert!(err.contains("non-loopback"), "msg: {err}");
    }

    #[test]
    fn listen_allows_non_loopback_when_tls_configured() {
        validate_listen_security("0.0.0.0:8443", true, false).unwrap();
        validate_listen_security("203.0.113.1:443", true, false).unwrap();
    }

    #[test]
    fn listen_allows_non_loopback_when_opt_in_set() {
        // Production / e2e pattern: same-host nginx terminates TLS, omts binds
        // 127.0.0.1 (already loopback). But the opt-in also covers the
        // host-network docker case where the operator deliberately exposes a
        // plaintext port to a reverse proxy on another machine.
        validate_listen_security("0.0.0.0:8443", false, true).unwrap();
        validate_listen_security(":8443", false, true).unwrap();
    }

    // R12b: /auth/test is default-deny — only an explicit testing role may
    // enable it, and the token must be at least 32 characters.
    const LONG_TEST_TOKEN: &str = "e2e-test-0123456789abcdef0123456789abcdef";

    #[test]
    fn test_auth_rejected_for_production_role() {
        let err = validate_test_auth_config(true, LONG_TEST_TOKEN, Some(" production "))
            .expect_err("production role must reject test auth");

        assert!(
            err.contains("OMT_ENV_ROLE must be testing"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn test_auth_rejected_when_role_unset_or_not_testing() {
        validate_test_auth_config(true, LONG_TEST_TOKEN, None)
            .expect_err("unset role must reject test auth (default-deny)");
        validate_test_auth_config(true, LONG_TEST_TOKEN, Some(""))
            .expect_err("empty role must reject test auth");
        validate_test_auth_config(true, LONG_TEST_TOKEN, Some("dev"))
            .expect_err("unknown role must reject test auth");
    }

    #[test]
    fn test_auth_allowed_for_testing_role() {
        validate_test_auth_config(true, LONG_TEST_TOKEN, Some("testing"))
            .expect("testing role may enable test auth");
        validate_test_auth_config(true, LONG_TEST_TOKEN, Some(" Test "))
            .expect("'test' role alias (case/whitespace-insensitive) may enable test auth");
    }

    #[test]
    fn test_auth_enforces_minimum_token_length() {
        let short = "x".repeat(31);
        validate_test_auth_config(true, &short, Some("testing"))
            .expect_err("31-char token must be rejected");
        let exact = "x".repeat(32);
        validate_test_auth_config(true, &exact, Some("testing")).expect("32-char token must pass");
    }

    #[test]
    fn test_auth_disabled_is_allowed_for_production_role() {
        validate_test_auth_config(false, LONG_TEST_TOKEN, Some("production"))
            .expect("disabled test auth should not block production startup");
        validate_test_auth_config(true, "", Some("production"))
            .expect("empty test token does not mount /auth/test");
    }

    #[test]
    fn crypto_secret_prefers_cli_value() {
        let resolved = resolve_crypto_secret(
            "cli-secret",
            Some("legacy-env-secret"),
            Some("db-secret".to_string()),
        );
        assert_eq!(resolved, "cli-secret");
    }

    #[test]
    fn crypto_secret_falls_back_to_legacy_env() {
        let resolved =
            resolve_crypto_secret("", Some("legacy-env-secret"), Some("db-secret".to_string()));
        assert_eq!(resolved, "legacy-env-secret");
    }

    #[test]
    fn crypto_secret_falls_back_to_db_config() {
        let resolved = resolve_crypto_secret("", None, Some("db-secret".to_string()));
        assert_eq!(resolved, "db-secret");
    }

    #[test]
    fn bootstrap_password_file_writes_sibling_to_db_with_mode_0600() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = super::write_bootstrap_password_file(
            tmp.path().to_str().unwrap(),
            "username: admin\npassword: hunter2\n",
        )
        .expect("write must succeed in fresh tempdir");

        assert_eq!(path.parent().unwrap(), tmp.path());
        assert_eq!(path.file_name().unwrap(), "bootstrap-admin-password.txt");

        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains("hunter2"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "bootstrap password file must be 0600");
        }
    }

    #[tokio::test]
    async fn kdf_salt_generated_on_fresh_db() {
        let (store, _db) = omts_storage::test_support::test_store().await;
        let s1 = super::resolve_or_create_kdf_salt(&store)
            .await
            .expect("first call generates");
        assert_eq!(s1.len(), 16);
        let s2 = super::resolve_or_create_kdf_salt(&store)
            .await
            .expect("second call reuses");
        assert_eq!(s1, s2, "salt must be stable across calls on the same DB");
    }

    #[tokio::test]
    async fn kdf_salt_refuses_to_regenerate_on_corruption() {
        let (store, _db) = omts_storage::test_support::test_store().await;
        // Plant garbage that isn't base64.
        store
            .set_config(super::KDF_SALT_KEY, "!!!!not-base64!!!!")
            .await
            .unwrap();
        let err = super::resolve_or_create_kdf_salt(&store)
            .await
            .expect_err("corrupt salt row must abort, not regenerate");
        assert!(err.contains("not valid base64"), "msg: {err}");
    }

    async fn seed_user(store: &omts_storage::Store, id: &str, totp_secret_encrypted: &str) {
        let now = chrono::Utc::now();
        store
            .create_user(&omt_common::models::User {
                id: id.to_string(),
                username: format!("u-{id}"),
                display_name: format!("U {id}"),
                email: String::new(),
                password_hash: "x".to_string(),
                role: "admin".to_string(),
                totp_secret_encrypted: totp_secret_encrypted.to_string(),
                totp_enabled: !totp_secret_encrypted.is_empty(),
                status: "active".to_string(),
                auth_version: 0,
                created_at: now,
                updated_at: now,
                file_relay_policy: None,
                file_relay_bps: None,
                p2p_relay_deny: false,
                last_login_at: None,
                disabled_at: None,
                inactivity_exempt: false,
                pending_recovery_hint: None,
            })
            .await
            .expect("seed user");
    }

    async fn seed_provider(store: &omts_storage::Store, id: &str, app_secret_encrypted: &str) {
        let now = chrono::Utc::now();
        store
            .create_oauth_provider(&omt_common::models::OAuthProvider {
                id: id.to_string(),
                display_name: id.to_string(),
                provider_type: "feishu".to_string(),
                app_id: "app-id".to_string(),
                app_secret_encrypted: app_secret_encrypted.to_string(),
                redirect_uri: "https://example.invalid/cb".to_string(),
                redirect_uris: omt_common::models::OAuthRedirectUris::from_legacy(
                    "https://example.invalid/cb",
                ),
                native_callback_supported: false,
                native_callback_registered: false,
                enabled: true,
                config_json: "{}".to_string(),
                native_scope_confirmed: false,
                created_at: now,
                updated_at: now,
            })
            .await
            .expect("seed provider");
    }

    #[tokio::test]
    async fn kdf_salt_refuses_when_v1_user_totp_exists_but_salt_row_is_missing() {
        // Genuine corruption: an existing v1-TOTP-enabled user row depends on
        // the salt, but the salt row is gone. Regenerating would orphan it.
        let (store, _db) = omts_storage::test_support::test_store().await;
        seed_user(&store, "u1", "v1:dGVzdA==").await;
        let err = super::resolve_or_create_kdf_salt(&store)
            .await
            .expect_err("must refuse to regenerate when v1 ciphertext exists");
        assert!(err.contains("v1 ciphertext"), "msg: {err}");
    }

    #[tokio::test]
    async fn kdf_salt_refuses_when_v1_oauth_provider_exists_but_salt_row_is_missing() {
        // Same corruption case via OAuth providers.
        let (store, _db) = omts_storage::test_support::test_store().await;
        seed_provider(&store, "feishu", "v1:placeholder").await;
        let err = super::resolve_or_create_kdf_salt(&store)
            .await
            .expect_err("must refuse when oauth providers carry v1 ciphertext");
        assert!(err.contains("v1 ciphertext"), "msg: {err}");
    }

    #[tokio::test]
    async fn kdf_salt_generates_when_db_has_only_v0_ciphertext() {
        // First upgrade from a pre-Argon2 binary: users and providers exist,
        // but every encrypted field is still legacy v0 (no `v1:` prefix). It
        // is SAFE to generate a fresh salt — legacy v0 records continue to
        // decrypt via the retained SHA-256 key, and only future writes start
        // using the new salt.
        let (store, _db) = omts_storage::test_support::test_store().await;
        // legacy ciphertext: pure base64, no v1 prefix
        seed_user(&store, "u1", "bGVnYWN5LWNpcGhlcnRleHQ=").await;
        seed_provider(&store, "feishu", "bGVnYWN5LXByb3ZpZGVy").await;
        let salt = super::resolve_or_create_kdf_salt(&store)
            .await
            .expect("v0-only upgrade path must generate a fresh salt");
        assert_eq!(salt.len(), 16);
        // Stable across calls now that the row exists.
        let salt2 = super::resolve_or_create_kdf_salt(&store)
            .await
            .expect("re-read");
        assert_eq!(salt, salt2);
    }

    #[tokio::test]
    async fn kdf_salt_refuses_short_row() {
        let (store, _db) = omts_storage::test_support::test_store().await;
        use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
        // 4 bytes of valid base64 — too short to be a real salt.
        store
            .set_config(super::KDF_SALT_KEY, &BASE64.encode([1u8, 2, 3, 4]))
            .await
            .unwrap();
        let err = super::resolve_or_create_kdf_salt(&store)
            .await
            .expect_err("short salt row must abort, not regenerate");
        assert!(err.contains("only 4 bytes"), "msg: {err}");
    }

    #[test]
    fn bootstrap_password_file_refuses_to_overwrite() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().to_str().unwrap();
        super::write_bootstrap_password_file(dir, "first").expect("initial write");
        let err = super::write_bootstrap_password_file(dir, "second")
            .expect_err("second write must fail because the file exists");
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
    }
}

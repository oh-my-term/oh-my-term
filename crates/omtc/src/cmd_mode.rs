//! Operating-mode switching (`omtc mode direct|network|omts|status`) and
//! offline-resilient `omts` deregistration (`omtc deregister`).

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::device_paths::{device_catalog_owner_path, device_catalog_pending_path};
use crate::runtime::count_live_holder_sessions;
#[cfg(test)]
use crate::launch::{LaunchMode, resolve_launch_from_config};
use omtc_lib::api::{ApiClient, SelfDeleteOutcome};
use omtc_lib::config::{ClientConfig, RunMode};
use serde::{Deserialize, Serialize};

use crate::cli_util::{normalize_release_host_arg, require_arg, validate_release_pubkey_b64};
const PENDING_DEREGISTER_FILE: &str = "pending-deregister.json";
const DEREGISTER_RETRY_DELAY: Duration = Duration::from_secs(1);

/// Stored `omts` credentials left behind when switching away from `omts` while
/// the server could not be reached for deregistration. Persisted with `0600`
/// permissions so the user can retry `omtc deregister` once connectivity returns.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct PendingDeregisterRecord {
    pub server_url: String,
    pub device_id: String,
    pub device_token: String,
    pub saved_at: String,
    pub last_error: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DeregisterOutcome {
    Completed { already_gone: bool, attempts: u8 },
    Deferred { error: String, path: PathBuf },
}

pub(crate) fn pending_deregister_path() -> PathBuf {
    ClientConfig::default_config_path().with_file_name(PENDING_DEREGISTER_FILE)
}

fn lock_pending_deregister(path: &Path) -> Result<std::fs::File, String> {
    use fs2::FileExt;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("creating {}: {e}", parent.display()))?;
    }
    let lock_path = path.with_extension("lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .map_err(|e| format!("opening {}: {e}", lock_path.display()))?;
    file.lock_exclusive()
        .map_err(|e| format!("locking {}: {e}", lock_path.display()))?;
    Ok(file)
}

pub(crate) fn load_pending_deregisters(path: &Path) -> Result<Vec<PendingDeregisterRecord>, String> {
    match std::fs::read(path) {
        Ok(bytes) => {
            if bytes.is_empty() {
                return Ok(Vec::new());
            }
            serde_json::from_slice(&bytes)
                .map_err(|e| format!("reading {}: {e}", path.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("reading {}: {e}", path.display())),
    }
}

pub(crate) fn save_pending_deregisters(
    path: &Path,
    records: &[PendingDeregisterRecord],
) -> Result<(), String> {
    if records.is_empty() {
        match std::fs::remove_file(path) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(format!("removing {}: {e}", path.display())),
        }
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("creating {}: {e}", parent.display()))?;
    }
    let payload = serde_json::to_vec_pretty(records)
        .map_err(|e| format!("serializing pending deregister records: {e}"))?;
    #[cfg(unix)]
    {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt;
        static TMP_SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp_path = path.with_extension(format!("tmp.{}.{}", std::process::id(), seq));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp_path)
            .map_err(|e| format!("writing {}: {e}", path.display()))?;
        if let Err(e) = file.write_all(&payload).and_then(|()| file.sync_all()) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(format!("writing {}: {e}", path.display()));
        }
        if let Err(e) = std::fs::rename(&tmp_path, path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(format!("writing {}: {e}", path.display()));
        }
    }
    #[cfg(not(unix))]
    {
        use std::io::Write as _;
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        let mut tmp = tempfile::NamedTempFile::new_in(parent)
            .map_err(|e| format!("writing {}: {e}", path.display()))?;
        tmp.write_all(&payload)
            .and_then(|()| tmp.as_file().sync_all())
            .map_err(|e| format!("writing {}: {e}", path.display()))?;
        // `NamedTempFile::persist` uses MoveFileExW(MOVEFILE_REPLACE_EXISTING)
        // on Windows so an existing file is never deleted before replacement.
        tmp.persist(path)
            .map_err(|e| format!("writing {}: {}", path.display(), e.error))?;
    }
    Ok(())
}

fn upsert_pending_deregister(path: &Path, record: PendingDeregisterRecord) -> Result<(), String> {
    let _lock = lock_pending_deregister(path)?;
    // Fail closed on corrupt JSON rather than silently wiping existing saved tokens.
    let mut records = load_pending_deregisters(path)?;
    if let Some(existing) = records
        .iter_mut()
        .find(|r| r.server_url == record.server_url && r.device_id == record.device_id)
    {
        *existing = record;
    } else {
        records.push(record);
    }
    save_pending_deregisters(path, &records)
}

fn remove_pending_deregister(path: &Path, server_url: &str, device_id: &str) -> Result<(), String> {
    let _lock = lock_pending_deregister(path)?;
    let mut records = load_pending_deregisters(path)?;
    let before = records.len();
    records.retain(|r| !(r.server_url == server_url && r.device_id == device_id));
    if records.len() != before {
        save_pending_deregisters(path, &records)?;
    }
    Ok(())
}

fn unix_timestamp_now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    format!("unix:{secs}")
}

fn direct_listen_summary(cfg: &ClientConfig) -> &str {
    cfg.direct_listen
        .as_deref()
        .unwrap_or("[::]:4222 (auto-bump up to 4242)")
}

fn parse_listen_arg_or_exit(value: &str) -> String {
    let addr: std::net::SocketAddr = value.parse().unwrap_or_else(|_| {
        eprintln!(
            "Error: --listen requires an IP address and nonzero port (e.g. [::]:4222 or 0.0.0.0:4222)"
        );
        std::process::exit(2);
    });
    if addr.port() == 0 {
        eprintln!("Error: --listen requires a nonzero port");
        std::process::exit(2);
    }
    value.to_string()
}

fn parse_authorized_keys_arg_or_exit(value: &str) -> String {
    if value.chars().any(char::is_control) {
        eprintln!("Error: --authorized-keys must not contain control characters");
        std::process::exit(2);
    }
    if !Path::new(value).is_absolute() {
        eprintln!("Error: --authorized-keys requires an absolute file path");
        std::process::exit(2);
    }
    value.to_string()
}

async fn print_direct_yaml_after_transition() {
    // Wait briefly for the newly started/taken-over direct listener to
    // write `direct.listen` so the printed YAML already contains live addresses.
    for _ in 0..20 {
        if crate::runtime::read_active_direct_listen().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    if let Ok((_listen, _addrs, _commit, _fp, yaml)) =
        crate::cmd_tofu_code::build_direct_yaml(None).await
    {
        println!("\n# Paste into omta (+ Device -> Direct):");
        print!("{yaml}");
    }
}

pub(crate) async fn print_direct_yaml_after_transition_pub() {
    print_direct_yaml_after_transition().await;
}

/// Human-readable one-line summary of the active mode for `omtc status` and `omtc mode`.
pub(crate) fn describe_mode(cfg: &ClientConfig) -> String {
    let derp_count = cfg
        .parsed_tailscale_derp_servers()
        .map(|v| v.len())
        .unwrap_or(0);
    let derp_suffix = if derp_count > 0 {
        format!(" + tailscale-derp ({derp_count} server(s))")
    } else {
        String::new()
    };
    match cfg.run_mode {
        Some(RunMode::Direct) => {
            format!(
                "direct (local only; listen: {}){derp_suffix}",
                direct_listen_summary(cfg)
            )
        }
        Some(RunMode::Tailscale) => {
            let mut parts = Vec::new();
            if derp_count > 0 {
                parts.push(format!("DERP ({derp_count} server(s))"));
            }
            if cfg.direct_enabled {
                parts.push(format!("direct ({})", direct_listen_summary(cfg)));
            }
            if parts.is_empty() {
                "tailscale (unconfigured)".into()
            } else {
                format!("tailscale ({})", parts.join(" + "))
            }
        }
        Some(RunMode::RetiredNetwork) => {
            "retired `network` mode (removed in v5.2.0; run `omtc mode tailscale`, `omtc mode direct`, or `omtc mode omts`)".to_string()
        }
        Some(RunMode::Omts) | None => {
            if cfg.server_url_cache.is_empty() || cfg.device_token.is_empty() {
                if let Some(addr) = crate::runtime::read_active_direct_listen() {
                    format!(
                        "direct (active via CLI on {addr}; run `omtc mode direct` to persist across restarts){derp_suffix}"
                    )
                } else {
                    "unconfigured (run `omtc mode direct`, `omtc mode tailscale`, or `omtc mode omts`)"
                        .into()
                }
            } else if crate::device_catalog::catalog_is_local(cfg) {
                if cfg.direct_enabled {
                    format!(
                        "omts (device-relay -> {}) + direct ({}){derp_suffix}",
                        cfg.server_url_cache,
                        direct_listen_summary(cfg)
                    )
                } else {
                    format!("omts (device-relay -> {}){derp_suffix}", cfg.server_url_cache)
                }
            } else {
                format!("omts (registered -> {})", cfg.server_url_cache)
            }
        }
    }
}

/// Attempt to deregister an existing `omts` device registration, retrying once
/// after `retry_delay`. If both attempts fail, persist the credentials to
/// `pending_path` (`0600`) so the user can manually run `omtc deregister` later.
pub(crate) async fn deregister_from_omts_with_retry(
    server_url: &str,
    device_id: &str,
    device_token: &str,
    pending_path: &Path,
    retry_delay: Duration,
) -> Result<DeregisterOutcome, String> {
    let api = ApiClient::new(server_url, device_token);
    let mut last_error = String::new();
    for attempt in 1..=2u8 {
        match api.self_delete_checked().await {
            Ok(SelfDeleteOutcome::Deleted) => {
                let _ = remove_pending_deregister(pending_path, server_url, device_id);
                return Ok(DeregisterOutcome::Completed {
                    already_gone: false,
                    attempts: attempt,
                });
            }
            Ok(SelfDeleteOutcome::AlreadyGone) => {
                let _ = remove_pending_deregister(pending_path, server_url, device_id);
                return Ok(DeregisterOutcome::Completed {
                    already_gone: true,
                    attempts: attempt,
                });
            }
            Err(err) => {
                last_error = err;
                if attempt == 1 {
                    eprintln!(
                        "Warning: failed to deregister from {server_url} ({last_error}); retrying once..."
                    );
                    tokio::time::sleep(retry_delay).await;
                }
            }
        }
    }

    let record = PendingDeregisterRecord {
        server_url: server_url.to_string(),
        device_id: device_id.to_string(),
        device_token: device_token.to_string(),
        saved_at: unix_timestamp_now(),
        last_error: last_error.clone(),
    };
    upsert_pending_deregister(pending_path, record)?;
    Ok(DeregisterOutcome::Deferred {
        error: last_error,
        path: pending_path.to_path_buf(),
    })
}

/// Durably pre-journal an outgoing `omts` registration in `pending-deregister.json`
/// BEFORE replacing `client.conf`, so a crash after `client.conf` is saved or a
/// corrupt pending file can never leave an orphaned server registration without
/// retry credentials.
fn prejournal_deregister(old_cfg: &ClientConfig, pending_path: &Path) -> Result<bool, String> {
    if old_cfg.server_url_cache.is_empty() || old_cfg.device_token.is_empty() {
        return Ok(false);
    }
    let record = PendingDeregisterRecord {
        server_url: old_cfg.server_url_cache.clone(),
        device_id: old_cfg.device_id.clone(),
        device_token: old_cfg.device_token.clone(),
        saved_at: unix_timestamp_now(),
        last_error: "pending deregistration after mode switch".into(),
    };
    upsert_pending_deregister(pending_path, record)?;
    Ok(true)
}

/// Before deregistering from a legacy `omts` server (which deletes server-side
/// `terminal_sessions` rows), export all pages of session metadata into local
/// `device-sessions.json` so names, groups, pending flags, and history are kept.
async fn export_legacy_catalog_before_leaving_omts(
    old_cfg: &ClientConfig,
    force: bool,
) -> Result<(), String> {
    if old_cfg.server_url_cache.is_empty()
        || old_cfg.device_token.is_empty()
        || crate::device_catalog::catalog_is_local(old_cfg)
    {
        return Ok(());
    }
    println!(
        "Exporting session metadata from {} before leaving omts...",
        old_cfg.server_url_cache
    );
    let catalog = crate::device_catalog::Catalog::open()?;
    match catalog.handoff_from_omts(old_cfg).await {
        Ok(()) => {
            println!("Session metadata exported to local device catalog.");
            Ok(())
        }
        Err(err) if force => {
            eprintln!(
                "Warning: could not export legacy session metadata from {} ({err}); continuing due to --force.",
                old_cfg.server_url_cache
            );
            Ok(())
        }
        Err(err) => Err(format!(
            "cannot export legacy session metadata from {} before deregistering ({err}). \
             Refusing to delete server-side session history/names; pass --force to switch anyway.",
            old_cfg.server_url_cache
        )),
    }
}

async fn try_deregister_previous_omts(
    old_cfg: &ClientConfig,
    pending_path: &Path,
) -> Result<(), String> {
    if old_cfg.server_url_cache.is_empty() || old_cfg.device_token.is_empty() {
        return Ok(());
    }
    println!(
        "Deregistering device {} from {}...",
        if old_cfg.device_id.is_empty() {
            "(unknown id)"
        } else {
            &old_cfg.device_id
        },
        old_cfg.server_url_cache
    );
    match deregister_from_omts_with_retry(
        &old_cfg.server_url_cache,
        &old_cfg.device_id,
        &old_cfg.device_token,
        pending_path,
        DEREGISTER_RETRY_DELAY,
    )
    .await
    {
        Ok(DeregisterOutcome::Completed {
            already_gone: false,
            attempts,
        }) => {
            println!(
                "Deregistered from {} (attempt {attempts}).",
                old_cfg.server_url_cache
            );
            Ok(())
        }
        Ok(DeregisterOutcome::Completed {
            already_gone: true,
            ..
        }) => {
            println!(
                "Device was already removed on {} — continuing switch.",
                old_cfg.server_url_cache
            );
            Ok(())
        }
        Ok(DeregisterOutcome::Deferred { error, path }) => {
            eprintln!(
                "Warning: deregister from {} failed after retry ({error}).\n\
                 Saved deregister credentials to {} (0600).\n\
                 Run `omtc deregister` later when the server is reachable; completing mode switch now.",
                old_cfg.server_url_cache,
                path.display()
            );
            Ok(())
        }
        Err(save_err) => Err(format!(
            "deregister failed AND could not persist pending credentials ({save_err}); aborting mode switch so existing credentials in client.conf are not lost"
        )),
    }
}

/// Retry all entries stored in `pending_path` (each gets 1 automatic retry).
/// Returns `(cleared_count, remaining_failed_records)`.
pub(crate) async fn retry_pending_deregisters_at(
    pending_path: &Path,
    retry_delay: Duration,
) -> Result<(usize, Vec<PendingDeregisterRecord>), String> {
    let records = {
        let _lock = lock_pending_deregister(pending_path)?;
        load_pending_deregisters(pending_path)?
    };
    if records.is_empty() {
        return Ok((0, Vec::new()));
    }
    let mut cleared = 0usize;
    let mut succeeded_keys: Vec<(String, String)> = Vec::new();
    let mut updated_errors: std::collections::HashMap<(String, String), String> =
        std::collections::HashMap::new();
    for rec in records {
        let api = ApiClient::new(&rec.server_url, &rec.device_token);
        let mut done = false;
        let mut last_err = String::new();
        for attempt in 1..=2u8 {
            match api.self_delete_checked().await {
                Ok(SelfDeleteOutcome::Deleted) => {
                    println!("Deregistered {} from {}.", rec.device_id, rec.server_url);
                    cleared += 1;
                    done = true;
                    break;
                }
                Ok(SelfDeleteOutcome::AlreadyGone) => {
                    println!(
                        "Device {} was already removed on {} — cleared.",
                        rec.device_id, rec.server_url
                    );
                    cleared += 1;
                    done = true;
                    break;
                }
                Err(e) => {
                    last_err = e;
                    if attempt == 1 {
                        tokio::time::sleep(retry_delay).await;
                    }
                }
            }
        }
        let key = (rec.server_url.clone(), rec.device_id.clone());
        if done {
            succeeded_keys.push(key);
        } else {
            eprintln!(
                "Still failed to deregister {} from {}: {last_err}",
                rec.device_id, rec.server_url
            );
            updated_errors.insert(key, last_err);
        }
    }
    // Re-read under lock and merge so any record appended concurrently while
    // network calls were in flight is preserved.
    let remaining = {
        let _lock = lock_pending_deregister(pending_path)?;
        let mut current = load_pending_deregisters(pending_path)?;
        current.retain(|r| {
            !succeeded_keys
                .iter()
                .any(|(s, d)| s == &r.server_url && d == &r.device_id)
        });
        for r in &mut current {
            if let Some(err) = updated_errors.get(&(r.server_url.clone(), r.device_id.clone())) {
                r.last_error = err.clone();
            }
        }
        save_pending_deregisters(pending_path, &current)?;
        current
    };
    Ok((cleared, remaining))
}

/// Best-effort flush of `pending-deregister.json` during `omtc uninstall`.
pub(crate) async fn flush_pending_deregisters_best_effort() {
    let path = pending_deregister_path();
    if let Ok(records) = load_pending_deregisters(&path)
        && !records.is_empty()
    {
        let _ = retry_pending_deregisters_at(&path, Duration::from_millis(300)).await;
    }
}

/// Print pending deregister reminder if any records exist on disk.
pub(crate) fn print_pending_deregister_notice() {
    let path = pending_deregister_path();
    if let Ok(records) = load_pending_deregisters(&path)
        && !records.is_empty()
    {
        println!(
            "pending omts deregister: {} device(s) saved in {} (run `omtc deregister` to retry)",
            records.len(),
            path.display()
        );
        for rec in &records {
            println!(
                "  - {} @ {} (saved {}, last error: {})",
                rec.device_id, rec.server_url, rec.saved_at, rec.last_error
            );
        }
    }
}

async fn apply_mode_transport_transition(no_restart: bool) {
    if no_restart {
        println!("Mode saved (--no-restart set; run `omtc takeover` or `omtc start` to apply).");
        return;
    }
    let running = matches!(
        crate::runtime::assess_transport_state(),
        crate::runtime::TransportHeal::Tracked(_) | crate::runtime::TransportHeal::Reregister(_)
    );
    if running {
        println!("Switching running transport (preserving active terminal sessions)...");
        let args = [crate::cmd_takeover::KEEP_HOLDER_FLAG.to_string()];
        crate::cmd_takeover::cmd_terminal_takeover(&args).await;
    } else {
        println!("Starting transport in the new mode...");
        crate::daemon_ctl::start_daemon_background();
    }
}

pub(crate) async fn apply_mode_transport_transition_pub(no_restart: bool) {
    apply_mode_transport_transition(no_restart).await;
}

// ---------------------------------------------------------------------------
// CLI entrypoints: `omtc mode ...` and `omtc deregister`
// ---------------------------------------------------------------------------

pub(crate) async fn cmd_mode(args: &[String]) {
    let sub = args.first().map(String::as_str).unwrap_or("status");
    match sub {
        "status" | "show" => cmd_mode_status(),
        "direct" | "local" => cmd_mode_direct(&args[1..]).await,
        "tailscale" | "ts" => cmd_mode_tailscale(&args[1..]).await,
        "network" | "mesh" => {
            eprintln!("omtc mode network: device network mode has been removed; use `omtc mode tailscale` instead.");
            std::process::exit(2);
        }
        "omts" | "server" => cmd_mode_omts(&args[1..]).await,
        "deregister" => cmd_deregister(&args[1..]).await,
        "-h" | "--help" | "help" => {
            crate::cli_help::cmd_help(&["mode".to_string()]);
        }
        other => {
            eprintln!(
                "omtc mode: unknown mode '{other}' (expected: status, direct, tailscale, omts, deregister)"
            );
            std::process::exit(2);
        }
    }
}

fn cmd_mode_status() {
    let cfg_path = ClientConfig::default_config_path();
    match ClientConfig::load_or_absent(&cfg_path) {
        Ok(cfg) => {
            println!("mode: {}", describe_mode(&cfg));
            if !cfg.device_id.is_empty() {
                println!("device_id: {}", cfg.device_id);
            }
            if let Some(listen) = cfg.direct_listen.as_deref() {
                println!("saved direct_listen: {listen}");
            }
            if let Some(ak) = cfg.direct_authorized_keys.as_deref() {
                println!("saved direct_authorized_keys: {ak}");
            }
            if let Ok(derp_servers) = cfg.parsed_tailscale_derp_servers()
                && !derp_servers.is_empty()
            {
                let urls: Vec<&str> = derp_servers.iter().map(|s| s.url.as_str()).collect();
                println!("saved tailscale_derp_servers: {}", urls.join(", "));
            }
        }
        Err(e) => {
            eprintln!("Error reading {}: {e}", cfg_path.display());
            std::process::exit(1);
        }
    }
    print_pending_deregister_notice();
}

async fn cmd_mode_direct(args: &[String]) {
    let mut listen_arg: Option<String> = None;
    let mut clear_listen = false;
    let mut authorized_keys_arg: Option<String> = None;
    let mut keep_omts = false;
    let mut no_restart = false;
    let mut force = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => return crate::cli_help::cmd_help(&["mode".into()]),
            "--listen" => {
                let value = require_arg(args, i, "--listen");
                listen_arg = Some(parse_listen_arg_or_exit(&value));
                i += 2;
            }
            "--default-listen" => {
                clear_listen = true;
                i += 1;
            }
            "--authorized-keys" => {
                let value = require_arg(args, i, "--authorized-keys");
                authorized_keys_arg = Some(parse_authorized_keys_arg_or_exit(&value));
                i += 2;
            }
            "--keep-omts" => {
                keep_omts = true;
                i += 1;
            }
            "--no-restart" => {
                no_restart = true;
                i += 1;
            }
            "--force" => {
                force = true;
                i += 1;
            }
            other => {
                eprintln!("omtc mode direct: unknown option '{other}'");
                std::process::exit(2);
            }
        }
    }

    if keep_omts {
        let mut forwarded = vec!["--device-relay".to_string(), "--direct".to_string()];
        if let Some(listen) = listen_arg {
            forwarded.push("--listen".into());
            forwarded.push(listen);
        }
        if clear_listen {
            forwarded.push("--default-listen".into());
        }
        if let Some(ak) = authorized_keys_arg {
            forwarded.push("--authorized-keys".into());
            forwarded.push(ak);
        }
        if no_restart {
            forwarded.push("--no-restart".into());
        }
        if force {
            forwarded.push("--force".into());
        }
        cmd_mode_omts(&forwarded).await;
        return;
    }

    let cfg_path = ClientConfig::default_config_path();
    let mut cfg = match ClientConfig::load_or_absent(&cfg_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Error reading {}: {e}", cfg_path.display());
            std::process::exit(1);
        }
    };

    let old_cfg = cfg.clone();
    let pending_path = pending_deregister_path();

    if let Err(e) = export_legacy_catalog_before_leaving_omts(&old_cfg, force).await {
        eprintln!("Error: {e}");
        std::process::exit(1);
    }
    let prejournaled = match prejournal_deregister(&old_cfg, &pending_path) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("Error recording pending deregistration before switching mode: {e}");
            std::process::exit(1);
        }
    };

    cfg.device_id.clear();
    cfg.device_token.clear();
    cfg.server_url_cache.clear();
    cfg.run_mode = Some(RunMode::Direct);
    cfg.direct_enabled = true;
    if clear_listen {
        cfg.direct_listen = None;
    } else if let Some(l) = listen_arg {
        cfg.direct_listen = Some(l);
    }
    if let Some(ak) = authorized_keys_arg {
        cfg.direct_authorized_keys = Some(ak);
    }

    // Persist the new config FIRST; if saving fails, undo the pre-journaled
    // pending entry so the untouched old registration stays active.
    if let Err(e) = cfg.save(&cfg_path) {
        if prejournaled {
            let _ = remove_pending_deregister(
                &pending_path,
                &old_cfg.server_url_cache,
                &old_cfg.device_id,
            );
        }
        eprintln!("Error saving {}: {e}", cfg_path.display());
        std::process::exit(1);
    }
    let _ = crate::device_catalog::commit_single_catalog_owner("");
    if let Err(e) = try_deregister_previous_omts(&old_cfg, &pending_path).await {
        eprintln!(
            "Warning: mode switched to direct; old omts deregistration remains queued in {} ({e}).",
            pending_path.display()
        );
    }
    println!("Switched mode to: {}", describe_mode(&cfg));
    apply_mode_transport_transition(no_restart).await;

    if !no_restart {
        print_direct_yaml_after_transition().await;
    }
}

async fn cmd_mode_tailscale(args: &[String]) {
    if crate::derp_config::has_help_flag(args, &["--listen", "--authorized-keys"]) {
        crate::cli_help::cmd_help(&["mode".into()]);
        return;
    }
    let (derp_specs, rest) = match crate::derp_config::parse_derp_cli_args(args) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("omtc mode tailscale: {e}");
            std::process::exit(2);
        }
    };
    let mut direct_toggle: Option<bool> = None;
    let mut listen_arg: Option<String> = None;
    let mut clear_listen = false;
    let mut clear_derp = false;
    let mut authorized_keys_arg: Option<String> = None;
    let mut no_restart = false;
    let mut force = false;

    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "-h" | "--help" => return crate::cli_help::cmd_help(&["mode".into()]),
            "--direct" => {
                direct_toggle = Some(true);
                i += 1;
            }
            "--no-direct" => {
                direct_toggle = Some(false);
                i += 1;
            }
            "--listen" => {
                let value = require_arg(&rest, i, "--listen");
                listen_arg = Some(parse_listen_arg_or_exit(&value));
                direct_toggle = Some(true);
                i += 2;
            }
            "--default-listen" => {
                clear_listen = true;
                i += 1;
            }
            "--clear-derp" => {
                clear_derp = true;
                i += 1;
            }
            "--authorized-keys" => {
                let value = require_arg(&rest, i, "--authorized-keys");
                authorized_keys_arg = Some(parse_authorized_keys_arg_or_exit(&value));
                i += 2;
            }
            "--no-restart" => {
                no_restart = true;
                i += 1;
            }
            "--force" => {
                force = true;
                i += 1;
            }
            other => {
                eprintln!("omtc mode tailscale: unknown option '{other}'");
                std::process::exit(2);
            }
        }
    }

    let cfg_path = ClientConfig::default_config_path();
    let mut cfg = match ClientConfig::load_or_absent(&cfg_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Error reading {}: {e}", cfg_path.display());
            std::process::exit(1);
        }
    };

    let effective_derp = if clear_derp {
        Vec::new()
    } else if !derp_specs.is_empty() {
        derp_specs
    } else {
        let existing = match cfg.parsed_tailscale_derp_servers() {
            Ok(list) => list,
            Err(e) => {
                eprintln!(
                    "Error: existing tailscale_derp_servers in {} is invalid ({e}); fix it or pass --derp / --clear-derp to replace it",
                    cfg_path.display()
                );
                std::process::exit(1);
            }
        };
        if existing.is_empty() && !cfg.tailscale_derp_explicitly_disabled() {
            vec![omt_common::models::DerpServerSpec::default_public()]
        } else {
            existing
        }
    };
    let effective_direct = direct_toggle.unwrap_or(
        if cfg.run_mode == Some(RunMode::Tailscale) {
            cfg.direct_enabled
        } else {
            true
        },
    );
    if !effective_direct && effective_derp.is_empty() {
        eprintln!(
            "Error: tailscale mode with --no-direct requires at least one --derp <url> (or --derp-map)"
        );
        std::process::exit(2);
    }

    let encoded_derp = match crate::derp_config::encode_derp_servers_conf(&effective_derp) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("Error: {e}");
            std::process::exit(2);
        }
    };
    // Ensure persistent DERP node_key is created before starting transport.
    if !effective_derp.is_empty()
        && let Err(e) = crate::derp_config::load_or_create_derp_keypair()
    {
        eprintln!("Error initializing DERP keypair: {e}");
        std::process::exit(1);
    }

    let old_cfg = cfg.clone();
    let pending_path = pending_deregister_path();
    if let Err(e) = export_legacy_catalog_before_leaving_omts(&old_cfg, force).await {
        eprintln!("Error: {e}");
        std::process::exit(1);
    }
    let prejournaled = match prejournal_deregister(&old_cfg, &pending_path) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("Error recording pending deregistration before switching mode: {e}");
            std::process::exit(1);
        }
    };

    cfg.device_id.clear();
    cfg.device_token.clear();
    cfg.server_url_cache.clear();
    cfg.run_mode = Some(RunMode::Tailscale);
    cfg.direct_enabled = effective_direct;
    cfg.tailscale_derp_servers = if clear_derp {
        Some("off".into())
    } else {
        encoded_derp
    };
    if clear_listen {
        cfg.direct_listen = None;
    } else if let Some(l) = listen_arg {
        cfg.direct_listen = Some(l);
    }
    if let Some(ak) = authorized_keys_arg {
        cfg.direct_authorized_keys = Some(ak);
    }

    if let Err(e) = cfg.save(&cfg_path) {
        if prejournaled {
            let _ = remove_pending_deregister(
                &pending_path,
                &old_cfg.server_url_cache,
                &old_cfg.device_id,
            );
        }
        eprintln!("Error saving {}: {e}", cfg_path.display());
        std::process::exit(1);
    }
    let _ = crate::device_catalog::commit_single_catalog_owner("");
    if let Err(e) = try_deregister_previous_omts(&old_cfg, &pending_path).await {
        eprintln!(
            "Warning: mode switched to tailscale; old omts deregistration remains queued in {} ({e}).",
            pending_path.display()
        );
    }
    println!("Switched mode to: {}", describe_mode(&cfg));
    apply_mode_transport_transition(no_restart).await;
    if !no_restart {
        print_direct_yaml_after_transition().await;
    }
}

async fn cmd_mode_omts(args: &[String]) {
    let mut name = String::new();
    let mut code = String::new();
    let mut reg_token = String::new();
    let mut server_url = String::new();
    let mut release_pubkey_b64: Option<String> = None;
    let mut release_host: Option<String> = None;
    let mut insecure = false;
    let mut yes = false;
    let mut stdin_creds = false;
    let mut argv_creds_seen = false;
    let mut device_relay = false;
    let mut explicit_legacy = false;
    let mut direct_toggle: Option<bool> = None;
    let mut listen_arg: Option<String> = None;
    let mut clear_listen = false;
    let mut authorized_keys_arg: Option<String> = None;
    let mut no_restart = false;
    let mut force = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => return crate::cli_help::cmd_help(&["mode".into()]),
            "--name" | "-n" => {
                name = require_arg(args, i, "--name");
                i += 2;
            }
            "--code" | "-c" => {
                argv_creds_seen = true;
                code = require_arg(args, i, "--code");
                i += 2;
            }
            "--reg-token" | "-r" => {
                argv_creds_seen = true;
                reg_token = require_arg(args, i, "--reg-token");
                i += 2;
            }
            "--server-url" | "-s" => {
                argv_creds_seen = true;
                server_url = require_arg(args, i, "--server-url");
                i += 2;
            }
            "--release-pubkey" => {
                release_pubkey_b64 = Some(require_arg(args, i, "--release-pubkey"));
                i += 2;
            }
            "--release-host" => {
                let value = require_arg(args, i, "--release-host");
                release_host = Some(normalize_release_host_arg("--release-host", &value));
                i += 2;
            }
            "--insecure" => {
                insecure = true;
                i += 1;
            }
            "--yes" | "-y" => {
                yes = true;
                i += 1;
            }
            "--stdin-creds" => {
                stdin_creds = true;
                i += 1;
            }
            "--device-relay" => {
                device_relay = true;
                i += 1;
            }
            "--legacy" => {
                explicit_legacy = true;
                i += 1;
            }
            "--direct" => {
                direct_toggle = Some(true);
                i += 1;
            }
            "--no-direct" => {
                direct_toggle = Some(false);
                i += 1;
            }
            "--listen" => {
                let value = require_arg(args, i, "--listen");
                listen_arg = Some(parse_listen_arg_or_exit(&value));
                direct_toggle = Some(true);
                i += 2;
            }
            "--default-listen" => {
                clear_listen = true;
                i += 1;
            }
            "--authorized-keys" => {
                let value = require_arg(args, i, "--authorized-keys");
                authorized_keys_arg = Some(parse_authorized_keys_arg_or_exit(&value));
                i += 2;
            }
            "--no-restart" => {
                no_restart = true;
                i += 1;
            }
            "--force" => {
                force = true;
                i += 1;
            }
            other => {
                eprintln!("omtc mode omts: unknown option '{other}'");
                std::process::exit(2);
            }
        }
    }

    if explicit_legacy && direct_toggle == Some(true) {
        eprintln!(
            "Error: --direct / --listen cannot be combined with --legacy (direct listening requires device-relay / device-owned catalog)"
        );
        std::process::exit(2);
    }
    if direct_toggle == Some(true) {
        device_relay = true;
    }

    if device_relay && explicit_legacy {
        eprintln!("Error: --device-relay and --legacy cannot be combined");
        std::process::exit(2);
    }

    if stdin_creds && argv_creds_seen {
        eprintln!(
            "Error: --stdin-creds cannot be combined with --code/-c, --reg-token/-r or --server-url/-s"
        );
        std::process::exit(2);
    }

    let cfg_path = ClientConfig::default_config_path();
    let old_cfg = match ClientConfig::load_or_absent(&cfg_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Error reading {}: {e}", cfg_path.display());
            std::process::exit(1);
        }
    };

    let explicit_yes = yes;
    let registering_new = stdin_creds || argv_creds_seen;
    let mut deregister_after_save: Option<ClientConfig> = None;
    let mut prejournaled_old = false;
    let mut target_uses_device_relay = false;
    let pending_path = pending_deregister_path();
    let mut cfg = if registering_new {
        if stdin_creds {
            match crate::cmd_register::read_stdin_creds()
            {
                Ok(creds) => {
                    if name.is_empty() {
                        name = creds.name.unwrap_or_default();
                    }
                    reg_token = creds.reg_token;
                    server_url = creds.server_url;
                    release_pubkey_b64 = creds.release_pubkey_b64;
                    if let Some(rh) = creds.release_host {
                        release_host = Some(normalize_release_host_arg("--release-host", &rh));
                    }
                    insecure = creds.insecure;
                    yes = true;
                }
                Err(e) => {
                    eprintln!("Error: {e}");
                    std::process::exit(2);
                }
            }
        }
        if insecure && (crate::cmd_register::is_public_host(&code)
            || crate::cmd_register::is_public_host(&server_url))
        {
            eprintln!("Error: --insecure refused for a public-looking host.");
            std::process::exit(2);
        }
        if !code.is_empty()
            && let Some(idx) = code.rfind('/')
            && idx > 0
        {
            let prefix = &code[..idx];
            reg_token = code[idx + 1..].to_string();
            if (prefix.starts_with("https://") || prefix.starts_with("http://"))
                && server_url.is_empty()
            {
                server_url = prefix.to_string();
            }
        }
        if name.is_empty() {
            let host = crate::cmd_register::hostname::get()
                .map(|h| h.to_string_lossy().to_string())
                .unwrap_or_else(|_| "unknown".to_string());
            let user = std::env::var("USER")
                .or_else(|_| std::env::var("LOGNAME"))
                .unwrap_or_else(|_| "unknown".to_string());
            name = format!("{user}@{host}");
        }
        if reg_token.is_empty() || server_url.is_empty() {
            eprintln!("Error: pass --code <server-url/reg-token> or --server-url <url> --reg-token <token>");
            std::process::exit(2);
        }
        if let Some(pk) = release_pubkey_b64.as_deref() {
            validate_release_pubkey_b64("--release-pubkey", pk);
        }
        let resolved_server_url = server_url.trim_end_matches('/').to_string();
        println!("Registering '{name}' with server: {resolved_server_url}");
        let is_tty = std::io::IsTerminal::is_terminal(&std::io::stdin());
        match crate::cmd_register::confirm_registration(
            &resolved_server_url,
            yes,
            is_tty,
            std::io::stdin(),
            std::io::stdout(),
        ) {
            Ok(true) => {}
            Ok(false) => {
                println!("Aborted.");
                std::process::exit(1);
            }
            Err(e) => {
                eprintln!("cannot read confirmation ({e}) — aborted. Pass --yes to skip.");
                std::process::exit(1);
            }
        }

        // Fail closed on holder queries and never let `--stdin-creds` imply
        // `--yes` for destroying live PTY sessions in legacy mode.
        let holder_check = count_live_holder_sessions().await;
        let has_or_unknown_live = match &holder_check {
            Ok(0) => false,
            Ok(_) | Err(_) => true,
        };
        if has_or_unknown_live && explicit_legacy && !explicit_yes {
            let detail = match &holder_check {
                Ok(n) => format!("{n} live terminal session(s) are running in pty-holder"),
                Err(err) => format!("cannot verify live sessions in pty-holder ({err})"),
            };
            eprintln!(
                "Error: {detail}. \
                 Legacy omts mode would terminate unknown live sessions on first reconcile. \
                 Omit --legacy to keep live sessions via device-relay, or pass --legacy --yes explicitly to discard them."
            );
            std::process::exit(2);
        }
        // When switching from direct/network/device-relay (or when a running
        // transport/holder could open sessions before takeover — e.g. under
        // `--no-restart`), prefer device-relay on v5 targets unless `--legacy`
        // was explicitly requested.
        let leaving_device_mode = matches!(
            old_cfg.run_mode,
            Some(RunMode::Direct | RunMode::Tailscale | RunMode::RetiredNetwork)
        )
            || crate::device_catalog::catalog_is_local(&old_cfg)
            || crate::runtime::read_active_direct_listen().is_some();
        let mut must_use_device_relay = device_relay || (has_or_unknown_live && !explicit_legacy);
        let try_device_relay = must_use_device_relay || (!explicit_legacy && leaving_device_mode);
        if has_or_unknown_live && !device_relay && must_use_device_relay {
            println!(
                "Live (or unverifiable) holder sessions detected; enabling device-relay on the new omts so live sessions are preserved."
            );
        }

        // Register with the new omts FIRST so a bad token/server never destroys
        // an existing registration.
        let api = ApiClient::new_with_insecure(&resolved_server_url, "", insecure);
        let resp = match api.register(&name, &reg_token).await {
            Ok(r) => r,
            Err(e) => {
                eprintln!("Error: {e}");
                std::process::exit(1);
            }
        };

        let fresh = crate::cmd_register::fresh_registered_client_config(
            resp.device_id.clone(),
            resp.device_token.clone(),
            resolved_server_url.clone(),
            release_pubkey_b64,
            release_host,
        );
        let candidate_cfg = crate::cmd_register::keep_release_preferences(fresh, old_cfg.clone());
        let cleanup_new_omts = |url: String, tok: String, insec: bool| async move {
            let cleanup_api = ApiClient::new_with_insecure(&url, &tok, insec);
            let _ = cleanup_api.self_delete_checked().await;
        };

        // Re-check holder after registration so a session opened by the old
        // transport during the register RTT is not killed by legacy reconcile.
        if !must_use_device_relay {
            let recheck = count_live_holder_sessions().await;
            if !matches!(recheck, Ok(0)) {
                if explicit_legacy && !explicit_yes {
                    cleanup_new_omts(
                        resolved_server_url.clone(),
                        resp.device_token.clone(),
                        insecure,
                    )
                    .await;
                    eprintln!(
                        "Error: live terminal session(s) appeared while registering; refusing --legacy without explicit --yes."
                    );
                    std::process::exit(1);
                } else if !explicit_legacy {
                    must_use_device_relay = true;
                }
            }
        }

        let leaving_different_omts = !old_cfg.device_token.is_empty()
            && !old_cfg.server_url_cache.is_empty()
            && (old_cfg.device_id != resp.device_id
                || old_cfg.server_url_cache != resolved_server_url);

        // Before deregistering legacy omts A (whether target B uses device-relay
        // or legacy), export A's session catalog into local device-sessions.json
        // unless `--force` was explicitly passed.
        if leaving_different_omts
            && !crate::device_catalog::catalog_is_local(&old_cfg)
            && let Err(e) = export_legacy_catalog_before_leaving_omts(&old_cfg, force).await
        {
            cleanup_new_omts(
                resolved_server_url.clone(),
                resp.device_token.clone(),
                insecure,
            )
            .await;
            eprintln!("Error: {e}");
            std::process::exit(1);
        }

        // Verify B accepts catalog-handoff using additive per-device markers so
        // A's `device-catalog-owner` is NEVER lost if B fails or if the process
        // exits before `client.conf` is saved.
        if must_use_device_relay || try_device_relay {
            let catalog = match crate::device_catalog::Catalog::open() {
                Ok(c) => c,
                Err(e) => {
                    cleanup_new_omts(
                        resolved_server_url.clone(),
                        resp.device_token.clone(),
                        insecure,
                    )
                    .await;
                    eprintln!("Error opening local device catalog: {e}");
                    std::process::exit(1);
                }
            };
            match catalog.handoff_from_omts(&candidate_cfg).await {
                Ok(()) => {
                    target_uses_device_relay = true;
                    device_relay = false; // Already handed off above
                }
                Err(e)
                    if !must_use_device_relay
                        && !crate::device_catalog::catalog_handoff_pending(&candidate_cfg)
                        && matches!(count_live_holder_sessions().await, Ok(0)) =>
                {
                    // Target omts is legacy-only (rejected pre-flip) and no live
                    // sessions exist; fall back cleanly to legacy mode.
                    tracing::debug!(%e, "target omts does not support device-relay; falling back to legacy mode");
                }
                Err(e) => {
                    let _ = crate::device_catalog::remove_marker_id(
                        &device_catalog_pending_path(),
                        &candidate_cfg.device_id,
                    );
                    cleanup_new_omts(
                        resolved_server_url.clone(),
                        resp.device_token.clone(),
                        insecure,
                    )
                    .await;
                    eprintln!(
                        "Error: target omts could not enable device-relay ({e}). \
                         Refusing to switch while live session(s) would be killed by legacy reconcile. \
                         Previous registration was kept untouched."
                    );
                    std::process::exit(1);
                }
            }
        }

        if leaving_different_omts {
            match prejournal_deregister(&old_cfg, &pending_path) {
                Ok(v) => prejournaled_old = v,
                Err(e) => {
                    let _ = crate::device_catalog::remove_marker_id(
                        &device_catalog_owner_path(),
                        &candidate_cfg.device_id,
                    );
                    let _ = crate::device_catalog::remove_marker_id(
                        &device_catalog_pending_path(),
                        &candidate_cfg.device_id,
                    );
                    cleanup_new_omts(
                        resolved_server_url.clone(),
                        resp.device_token.clone(),
                        insecure,
                    )
                    .await;
                    eprintln!("Error recording pending deregistration before switching mode: {e}");
                    std::process::exit(1);
                }
            }
            deregister_after_save = Some(old_cfg.clone());
        }
        candidate_cfg
    } else {
        if old_cfg.device_token.is_empty() || old_cfg.server_url_cache.is_empty() {
            eprintln!(
                "Error: this device is not registered with any omts server.\n\
                 Register while switching with:\n\
                 \x20 omtc mode omts --code <server-url>/<reg-token>\n\
                 \x20 omtc mode omts --server-url <url> --reg-token <token>"
            );
            std::process::exit(2);
        }
        target_uses_device_relay = crate::device_catalog::catalog_is_local(&old_cfg);
        old_cfg
    };

    cfg.run_mode = Some(RunMode::Omts);
    if let Some(enabled) = direct_toggle {
        cfg.direct_enabled = enabled;
    } else if explicit_legacy {
        cfg.direct_enabled = false;
    }
    if clear_listen {
        cfg.direct_listen = None;
    } else if let Some(l) = listen_arg {
        cfg.direct_listen = Some(l);
    }
    if let Some(ak) = authorized_keys_arg {
        cfg.direct_authorized_keys = Some(ak);
    }
    if let Err(e) = cfg.save(&cfg_path) {
        if registering_new {
            let _ = crate::device_catalog::remove_marker_id(
                &device_catalog_owner_path(),
                &cfg.device_id,
            );
            let _ = crate::device_catalog::remove_marker_id(
                &device_catalog_pending_path(),
                &cfg.device_id,
            );
            if prejournaled_old && let Some(ref prev_cfg) = deregister_after_save {
                let _ = remove_pending_deregister(
                    &pending_path,
                    &prev_cfg.server_url_cache,
                    &prev_cfg.device_id,
                );
            }
            let cleanup_api = ApiClient::new_with_insecure(&cfg.server_url_cache, &cfg.device_token, insecure);
            let _ = cleanup_api.self_delete_checked().await;
        }
        eprintln!("Error saving {}: {e}", cfg_path.display());
        std::process::exit(1);
    }
    if registering_new {
        if target_uses_device_relay {
            let _ = crate::device_catalog::commit_single_catalog_owner(&cfg.device_id);
        } else {
            let _ = crate::device_catalog::commit_single_catalog_owner("");
        }
    }
    if let Some(prev_cfg) = deregister_after_save
        && let Err(e) = try_deregister_previous_omts(&prev_cfg, &pending_path).await
    {
        eprintln!(
            "Warning: switched to new omts; old omts deregistration remains queued in {} ({e}).",
            pending_path.display()
        );
    }

    if device_relay {
        match crate::device_catalog::Catalog::open() {
            Ok(catalog) => {
                if let Err(e) = catalog.handoff_from_omts(&cfg).await {
                    eprintln!("Error enabling device-relay catalog handoff: {e}");
                    std::process::exit(1);
                }
            }
            Err(e) => {
                eprintln!("Error opening device catalog: {e}");
                std::process::exit(1);
            }
        }
    }

    println!("Switched mode to: {}", describe_mode(&cfg));
    apply_mode_transport_transition(no_restart).await;
    if !no_restart && cfg.direct_enabled {
        print_direct_yaml_after_transition().await;
    }
}

pub(crate) async fn cmd_deregister(args: &[String]) {
    let clear = args.iter().any(|a| a == "--clear");
    let path = pending_deregister_path();
    if clear {
        let _lock = match lock_pending_deregister(&path) {
            Ok(lock) => lock,
            Err(e) => {
                eprintln!("Error locking {}: {e}", path.display());
                std::process::exit(1);
            }
        };
        let count = load_pending_deregisters(&path).map(|v| v.len()).unwrap_or(0);
        if let Err(e) = save_pending_deregisters(&path, &[]) {
            eprintln!("Error clearing {}: {e}", path.display());
            std::process::exit(1);
        }
        println!("Cleared {count} pending deregister record(s).");
        return;
    }

    match retry_pending_deregisters_at(&path, DEREGISTER_RETRY_DELAY).await {
        Ok((0, remaining)) if remaining.is_empty() => {
            println!("No pending omts deregistrations.");
        }
        Ok((cleared, remaining)) if remaining.is_empty() => {
            println!("Completed {cleared} pending omts deregistration(s).");
        }
        Ok((cleared, remaining)) => {
            eprintln!(
                "Completed {cleared}, {} still pending in {} (pass `omtc deregister --clear` to drop).",
                remaining.len(),
                path.display()
            );
            std::process::exit(1);
        }
        Err(e) => {
            eprintln!("Error: {e}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn spawn_mock_omts(statuses: Vec<u16>) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_srv = calls.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let idx = calls_srv.fetch_add(1, Ordering::SeqCst);
                let code = statuses.get(idx).copied().unwrap_or(200);
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let _ = sock.read(&mut buf).await;
                    let resp = format!(
                        "HTTP/1.1 {code} TEST\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        (format!("http://{addr}"), calls)
    }

    #[tokio::test]
    async fn deregister_retries_once_and_succeeds_without_leaving_pending_file() {
        let (url, calls) = spawn_mock_omts(vec![503, 200]).await;
        let dir = tempfile::tempdir().unwrap();
        let pending = dir.path().join(PENDING_DEREGISTER_FILE);

        let outcome = deregister_from_omts_with_retry(
            &url,
            "dev-1",
            "tok-secret",
            &pending,
            Duration::from_millis(10),
        )
        .await
        .unwrap();

        assert_eq!(
            outcome,
            DeregisterOutcome::Completed {
                already_gone: false,
                attempts: 2
            }
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!(!pending.exists());
    }

    #[tokio::test]
    async fn deregister_persists_credentials_after_two_failures_and_manual_retry_clears_it() {
        let (url, calls) = spawn_mock_omts(vec![503, 500, 200]).await;
        let dir = tempfile::tempdir().unwrap();
        let pending = dir.path().join(PENDING_DEREGISTER_FILE);

        let outcome = deregister_from_omts_with_retry(
            &url,
            "dev-2",
            "tok-keep-me",
            &pending,
            Duration::from_millis(10),
        )
        .await
        .unwrap();

        assert!(matches!(outcome, DeregisterOutcome::Deferred { .. }));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!(pending.exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&pending).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "pending-deregister.json must be 0600");
        }

        let saved = load_pending_deregisters(&pending).unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].device_id, "dev-2");
        assert_eq!(saved[0].device_token, "tok-keep-me");
        assert_eq!(saved[0].server_url, url);

        // Later manual retry succeeds and removes the pending file.
        let (cleared, remaining) =
            retry_pending_deregisters_at(&pending, Duration::from_millis(10))
                .await
                .unwrap();
        assert_eq!(cleared, 1);
        assert!(remaining.is_empty());
        assert!(!pending.exists());
    }

    #[tokio::test]
    async fn deregister_treats_404_as_already_gone() {
        let (url, calls) = spawn_mock_omts(vec![404]).await;
        let dir = tempfile::tempdir().unwrap();
        let pending = dir.path().join(PENDING_DEREGISTER_FILE);

        let outcome = deregister_from_omts_with_retry(
            &url,
            "dev-3",
            "tok-old",
            &pending,
            Duration::from_millis(10),
        )
        .await
        .unwrap();

        assert_eq!(
            outcome,
            DeregisterOutcome::Completed {
                already_gone: true,
                attempts: 1
            }
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(!pending.exists());
    }

    #[test]
    fn resolve_launch_from_config_handles_direct_and_tailscale_modes() {
        let direct_cfg = ClientConfig {
            run_mode: Some(RunMode::Direct),
            direct_listen: Some("127.0.0.1:4225".into()),
            direct_authorized_keys: Some("/tmp/ak".into()),
            ..ClientConfig::default()
        };
        match resolve_launch_from_config(&direct_cfg).unwrap() {
            LaunchMode::Device {
                direct: Some(d),
                relay: false,
                tailscale_derp,
                authorized_keys: Some(ak),
            } => {
                assert_eq!(d.address.to_string(), "127.0.0.1:4225");
                assert!(!d.auto_bump);
                assert!(tailscale_derp.is_empty());
                assert_eq!(ak, PathBuf::from("/tmp/ak"));
            }
            _ => panic!("expected Direct device launch"),
        }

        let ts_cfg = ClientConfig {
            run_mode: Some(RunMode::Tailscale),
            direct_enabled: false,
            tailscale_derp_servers: Some(
                r#"[{"url":"https://1.2.3.4:3443","ip_derp":true}]"#.into(),
            ),
            ..ClientConfig::default()
        };
        match resolve_launch_from_config(&ts_cfg).unwrap() {
            LaunchMode::Device {
                direct: None,
                relay: false,
                tailscale_derp,
                ..
            } => {
                assert_eq!(tailscale_derp.len(), 1);
                assert!(tailscale_derp[0].ip_derp);
            }
            _ => panic!("expected Tailscale DERP-only launch"),
        }
        assert!(describe_mode(&ts_cfg).contains("tailscale (DERP (1 server(s)))"));
    }

    #[test]
    fn client_config_persists_run_mode_and_mode_fields_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let conf = dir.path().join("client.conf");
        let cfg = ClientConfig {
            run_mode: Some(RunMode::Tailscale),
            direct_enabled: true,
            direct_listen: Some("[::]:4222".into()),
            direct_authorized_keys: Some("/etc/omt/ak".into()),
            tailscale_derp_servers: Some(r#"[{"url":"https://1.2.3.4:3443","ip_derp":true}]"#.into()),
            ..ClientConfig::default()
        };
        cfg.save(&conf).unwrap();
        let loaded = ClientConfig::load(&conf).unwrap();
        assert_eq!(loaded.run_mode, Some(RunMode::Tailscale));
        assert!(loaded.direct_enabled);
        assert_eq!(loaded.direct_listen.as_deref(), Some("[::]:4222"));
        assert_eq!(loaded.direct_authorized_keys.as_deref(), Some("/etc/omt/ak"));
        assert_eq!(loaded.parsed_tailscale_derp_servers().unwrap().len(), 1);
    }

    #[test]
    fn corrupt_pending_deregister_file_is_not_silently_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let pending = dir.path().join(PENDING_DEREGISTER_FILE);
        std::fs::write(&pending, b"{corrupt json").unwrap();
        let rec = PendingDeregisterRecord {
            server_url: "https://omts.example".into(),
            device_id: "dev-x".into(),
            device_token: "tok-x".into(),
            saved_at: "unix:1".into(),
            last_error: "offline".into(),
        };
        let err = upsert_pending_deregister(&pending, rec).unwrap_err();
        assert!(err.contains("reading"));
        assert_eq!(std::fs::read(&pending).unwrap(), b"{corrupt json");
    }

    #[test]
    fn legacy_run_mode_network_loads_for_migration_but_is_rejected_at_launch() {
        let dir = tempfile::tempdir().unwrap();
        let conf = dir.path().join("client.conf");
        std::fs::write(
            &conf,
            "run_mode=network\nnetwork_server=https://old.example\nnetwork_name=team\nidentity_fp=SHA256:abc\n",
        )
        .unwrap();
        let loaded = ClientConfig::load(&conf).unwrap();
        assert_eq!(loaded.run_mode, Some(RunMode::RetiredNetwork));
        assert_eq!(loaded.identity_fp.as_deref(), Some("SHA256:abc"));
        let err = match resolve_launch_from_config(&loaded) {
            Err(e) => e,
            Ok(_) => panic!("expected RetiredNetwork launch to fail"),
        };
        assert!(err.contains("removed in v5.2.0"));

        // Migrating to Tailscale preserves other settings and drops retired mode.
        let mut migrated = loaded;
        migrated.run_mode = Some(RunMode::Tailscale);
        migrated.direct_enabled = true;
        migrated.save(&conf).unwrap();
        let reloaded = ClientConfig::load(&conf).unwrap();
        assert_eq!(reloaded.run_mode, Some(RunMode::Tailscale));
        assert_eq!(reloaded.identity_fp.as_deref(), Some("SHA256:abc"));
    }
}

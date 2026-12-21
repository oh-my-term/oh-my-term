/// Write a line to stdout without panicking on `EIO` / `EPIPE` (which happen after
/// killing the pty-holder that owns our controlling PTY).
pub(crate) fn write_stdout_line(msg: impl std::fmt::Display) {
    use std::io::Write;
    let _ = writeln!(std::io::stdout(), "{msg}");
}

/// Write a line to stderr without panicking on `EIO` / `EPIPE`.
pub(crate) fn write_stderr_line(msg: impl std::fmt::Display) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "{msg}");
}

use base64::{Engine, engine::general_purpose::STANDARD};
use std::path::{Path, PathBuf};

use omtc_lib::config::ClientConfig;

/// Last `n` non-empty lines of `path` (CRLF trimmed), joined with newlines.
/// None when the file is unreadable, empty, or not valid UTF-8. Used to
/// surface the launcher's side of a failed daemon handoff, which otherwise
/// only lands in autostart.log.
pub(crate) fn tail_lines(path: &Path, n: usize) -> Option<String> {
    let content = std::fs::read_to_string(path).ok()?;
    let tail: Vec<&str> = content
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.is_empty())
        .collect();
    if tail.is_empty() {
        return None;
    }
    let start = tail.len().saturating_sub(n);
    Some(tail[start..].join("\n"))
}

pub(crate) fn require_arg(args: &[String], i: usize, flag: &str) -> String {
    if i + 1 >= args.len() {
        eprintln!("Error: {} requires a value", flag);
        std::process::exit(1);
    }
    args[i + 1].clone()
}

pub(crate) fn has_flag(args: &[String], flag: &str) -> bool {
    args.iter().any(|a| a == flag)
}

pub(crate) fn validate_release_pubkey_b64(flag: &str, val: &str) -> [u8; 32] {
    match STANDARD.decode(val.as_bytes()) {
        Ok(bytes) if bytes.len() == 32 => {
            let mut pk = [0u8; 32];
            pk.copy_from_slice(&bytes);
            pk
        }
        Ok(bytes) => {
            eprintln!("omtc: {flag} must decode to 32 bytes, got {}", bytes.len());
            std::process::exit(2);
        }
        Err(e) => {
            eprintln!("omtc: {flag} is not valid base64: {e}");
            std::process::exit(2);
        }
    }
}

/// Validate and normalize the value of `init/register --release-host` — the
/// upgrade-channel base URL the installer records for a new install.
///
/// Same gate the downloader applies to every URL it fetches
/// (`omtc_lib::updater::is_permitted_update_url`): https, or plain http for
/// loopback dev rigs. A trailing slash is trimmed so the recorded value is
/// stable, and the normalized URL is returned for the caller to persist.
pub(crate) fn normalize_release_host_value(value: &str) -> Result<String, String> {
    let trimmed = value.trim().trim_end_matches('/');
    if omtc_lib::updater::is_permitted_update_url(trimmed) {
        Ok(trimmed.to_string())
    } else {
        Err(format!(
            "must be an https:// URL (plain http is allowed only for loopback \
             hosts like http://localhost:8080), got: {value}"
        ))
    }
}

/// Exiting wrapper around [`normalize_release_host_value`] for flag parsing.
pub(crate) fn normalize_release_host_arg(flag: &str, value: &str) -> String {
    match normalize_release_host_value(value) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("omtc: {flag} {e}");
            std::process::exit(2);
        }
    }
}

/// Get the canonical exe path for spawning child processes.
/// When running from a temp copy (OMT_REEXEC=1), returns the original install path.
pub(crate) fn original_exe_path() -> Result<PathBuf, String> {
    #[cfg(windows)]
    if std::env::var("OMT_REEXEC").is_ok() {
        // We're running from %TEMP%, return the original install path
        let install_dir = ClientConfig::default_config_path()
            .parent()
            .unwrap_or(std::path::Path::new("."))
            .to_path_buf();
        return Ok(install_dir.join("omtc.exe"));
    }
    std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .map_err(|e| format!("cannot find executable: {}", e))
}

/// The `release_host` the on-disk config snapshot must carry.
///
/// `env_host` (SC_RELEASE_HOST) is a PER-PROCESS override: it takes effect
/// where the channel is consumed (`cmd_upgrade` resolves env > disk >
/// server channel itself), never on disk. The snapshot therefore carries the
/// DISK value verbatim — `None` stays `None` — so a device that never
/// recorded a channel cannot get one permanently written by a single run
/// with the env var set (the env value would outlive the process and repoint
/// the device), and a recorded channel cannot be erased either.
fn persisted_release_host(env_host: Option<String>, disk_host: Option<String>) -> Option<String> {
    let _ = env_host;
    disk_host.filter(|h| !h.trim().is_empty())
}

/// Whether a base64 string decodes to a 32-byte Ed25519 public key — the
/// non-exiting validity probe used when choosing WHICH pin persists
/// (the flag-path validator `validate_release_pubkey_b64` exits instead).
pub(crate) fn is_valid_release_pubkey_b64(val: &str) -> bool {
    STANDARD
        .decode(val.as_bytes())
        .map(|b| b.len() == 32)
        .unwrap_or(false)
}

/// Decode a pin spelling to its 32 key bytes, for byte-wise comparison —
/// two spellings of the SAME key are not a conflict, only different keys
/// are (codex audit review: compare decoded bytes, not the strings).
fn decode_pin_bytes(val: &str) -> Option<[u8; 32]> {
    let bytes = STANDARD.decode(val.as_bytes()).ok()?;
    bytes.try_into().ok()
}

/// First 8 key bytes as hex — enough to eyeball WHICH two pins disagree
/// without dumping full anchor material into logs.
fn pin_fingerprint(val: &str) -> String {
    match decode_pin_bytes(val) {
        Some(bytes) => bytes.iter().take(8).map(|b| format!("{b:02x}")).collect(),
        None => "invalid".to_string(),
    }
}

/// The conflict warning for a valid env pin disagreeing (by decoded key
/// bytes) with a valid recorded pin. Shared by the env-merge path and the
/// plain disk-config path — the unit may carry ONLY the stale
/// SC_RELEASE_PUBKEY_B64 (post-rotation leftover, SC_SERVER_URL removed);
/// that boot still runs from disk and must still hear about the
/// disagreement (codex r2).
fn env_pin_conflict_warning(env_pubkey: Option<&str>, disk_pubkey: Option<&str>) -> Option<String> {
    let disk = disk_pubkey
        .map(str::trim)
        .filter(|t| !t.is_empty() && is_valid_release_pubkey_b64(t))?;
    let env = env_pubkey
        .map(str::trim)
        .filter(|t| !t.is_empty() && is_valid_release_pubkey_b64(t))?;
    if decode_pin_bytes(env).as_ref() == decode_pin_bytes(disk).as_ref() {
        return None;
    }
    Some(format!(
        "SC_RELEASE_PUBKEY_B64 disagrees with the recorded release pin \
         (env {}, disk {}); keeping the recorded pin — update the \
         environment after a key rotation",
        pin_fingerprint(env),
        pin_fingerprint(disk)
    ))
}

/// The release trust anchor (`release_pubkey_b64`) the on-disk config
/// snapshot must carry (4.2.32 audit F-2). Returns
/// `(pin, Option<warning>)`: the warning, when present, is for the caller
/// to print — boot continues either way.
///
/// Rules, in order:
/// - A recorded VALID anchor always wins; the env value never overwrites
///   it (one injected `omtc start` environment must not re-pin upgrades).
///   A CONFLICTING valid env anchor is expected after a legitimate
///   signing-key rotation (`omtc upgrade` rotates the disk pin while the
///   unit/container still carries the old SC_* value), so it is reported
///   as a warning, not a startup failure.
/// - A recorded INVALID (corrupt) anchor is an error — the caller must
///   stop WITHOUT saving, so the corrupt anchor is never silently erased
///   (erasing it would let the next env run fill in its own).
/// - A REGISTERED device with no anchor (e.g. after `omtc re-register`,
///   which keeps the identity but wipes the pin) stays anchor-less: the
///   env value must not set it — only a trusted installer sets pins on
///   registered devices.
/// - A truly UNREGISTERED device (no disk identity at all) may persist
///   the env pin: `SC_SERVER_URL` + `SC_RELEASE_PUBKEY_B64` is how first
///   bootstrap works, and refusing would strand those devices.
fn persisted_release_pubkey(
    env_pubkey: Option<String>,
    disk_pubkey: Option<String>,
    disk_registered: bool,
) -> Result<(Option<String>, Option<String>), String> {
    if let Some(disk) = disk_pubkey
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        if is_valid_release_pubkey_b64(disk) {
            let conflict = env_pin_conflict_warning(env_pubkey.as_deref(), Some(disk));
            return Ok((disk_pubkey, conflict));
        }
        return Err(format!(
            "recorded release_pubkey_b64 is corrupt (not base64/32 bytes): {} chars",
            disk.len()
        ));
    }
    if disk_registered {
        return Ok((None, None));
    }
    Ok((env_pubkey.filter(|v| is_valid_release_pubkey_b64(v)), None))
}

/// The registration identity (`device_id` / `device_token` /
/// `server_url_cache`) an env-derived config snapshot must carry — and the
/// transport must run with — when client.conf already holds one.
///
/// Same rule as [`persisted_release_host`], for the same reason: the SC_*
/// env vars are how a NOT-yet-registered device bootstraps (no client.conf
/// yet — the env values are the registration and may persist), but a single
/// run with `SC_SERVER_URL` set on an ALREADY-registered device must not
/// permanently re-point it at another host. 2026-09-20: `omtc takeover`
/// with `SC_SERVER_URL=<release channel>` rewrote client.conf wholesale;
/// the transport then 404-looped against the release host and `omtc
/// upgrade` resolved "server channel" to it (Dist layout → `/dist/` 404),
/// dropping the device off its server until the config was hand-repaired.
/// The disk identity wins whenever it exists; env fills only the blanks
/// (fresh bootstrap). The blank-protection is load-bearing for the tokens
/// too: a partial env run (only SC_SERVER_URL) must not blank device_id or
/// device_token in the persisted snapshot.
fn restore_registered_identity(cfg: &mut ClientConfig, disk: Option<ClientConfig>) {
    let Some(disk) = disk else { return };
    if !disk.device_id.trim().is_empty() {
        cfg.device_id = disk.device_id.clone();
    }
    if !disk.device_token.trim().is_empty() {
        cfg.device_token = disk.device_token.clone();
    }
    if !disk.server_url_cache.trim().is_empty() {
        cfg.server_url_cache = disk.server_url_cache.clone();
    }
}

/// Read the on-disk config for env-override decisions.
/// `Ok(None)` = no file (fresh bootstrap). `Err` = the file EXISTS but is
/// unreadable/unparseable — the caller must refuse env overrides rather
/// than treat this as "disk is blank" (F-2: a value we cannot inspect
/// must not be overwritable by one env run).
fn read_disk_config(path: &std::path::Path) -> Result<Option<ClientConfig>, String> {
    // `symlink_metadata`, not `Path::exists`: exists() swallows every error
    // into "absent", and a DANGLING symlink must read as "an entry we
    // cannot inspect" (refuse overrides), not "no config" (codex F-2
    // follow-up — the latter let one env run replace the link).
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("reading config: {e}")),
        Ok(_) => ClientConfig::load(path).map(Some),
    }
}

pub(crate) fn load_config_or_exit() -> ClientConfig {
    if let Some(mut cfg) = ClientConfig::load_from_env() {
        let config_path = ClientConfig::default_config_path();
        let disk = match read_disk_config(&config_path) {
            Ok(d) => d,
            Err(e) => {
                eprintln!(
                    "omtc: refusing to apply SC_* env overrides: cannot read existing config {}: {} \
                     (repair or remove the file, or unset the SC_* variables)",
                    config_path.display(),
                    e
                );
                std::process::exit(1);
            }
        };
        cfg.release_host = persisted_release_host(
            cfg.release_host.clone(),
            disk.as_ref().and_then(|d| d.release_host.clone()),
        );
        cfg.release_pubkey_b64 = match persisted_release_pubkey(
            cfg.release_pubkey_b64.clone(),
            disk.as_ref().and_then(|d| d.release_pubkey_b64.clone()),
            disk.as_ref()
                .is_some_and(|d| !d.device_id.trim().is_empty()),
        ) {
            Ok((pin, warning)) => {
                // A rotated disk pin with a stale env value is a legitimate
                // post-upgrade state: warn and keep booting (audit F-2).
                if let Some(w) = warning {
                    eprintln!("omtc: warning: {w}");
                }
                pin
            }
            Err(e) => {
                // Do NOT save: saving would erase the corrupt anchor and
                // open the slot for the next env run (codex18 P2-2).
                eprintln!(
                    "omtc: refusing to apply SC_* env overrides: {}: {} \
                     (repair or remove the config, or unset the SC_* variables)",
                    config_path.display(),
                    e
                );
                std::process::exit(1);
            }
        };
        restore_registered_identity(&mut cfg, disk);
        // Persisting the env-derived snapshot is how subprocesses (the
        // holder) see the same values — a failed save means the holder may
        // run with stale defaults, so say so loudly instead of ignoring it.
        if let Err(e) = cfg.save(&config_path) {
            eprintln!(
                "omtc: warning: could not persist config to {}: {} (subprocesses may run with different settings)",
                config_path.display(),
                e
            );
        }
        return cfg;
    }
    match ClientConfig::load(&ClientConfig::default_config_path()) {
        Ok(cfg) => {
            // Conflict diagnosis is decoupled from the SC_SERVER_URL gate
            // on env CONFIG loading (codex r2): a unit carrying only the
            // stale SC_RELEASE_PUBKEY_B64 — rotation leftover, server URL
            // removed — boots from disk here and must still warn.
            if let Some(w) = env_pin_conflict_warning(
                std::env::var("SC_RELEASE_PUBKEY_B64").ok().as_deref(),
                cfg.release_pubkey_b64.as_deref(),
            ) {
                eprintln!("omtc: warning: {w}");
            }
            cfg
        }
        Err(e) => {
            eprintln!("error loading config: {}", e);
            std::process::exit(1);
        }
    }
}

/// Read-only peek at the effective alive-session cap, honoring the same
/// precedence as `load_config_or_exit` (SC_* env override, then client.conf,
/// then default) but with NO side effects — no file persistence, no exit.
/// Used pre-runtime in main() to export OMT_MAX_ALIVE_SESSIONS for the
/// holder child.
pub(crate) fn peek_effective_max_alive_sessions() -> u64 {
    ClientConfig::load_from_env()
        .or_else(|| ClientConfig::load(&ClientConfig::default_config_path()).ok())
        .map(|cfg| cfg.effective_max_alive_sessions())
        .unwrap_or(omtc_lib::config::DEFAULT_MAX_ALIVE_SESSIONS)
}

pub(crate) fn resolve_server(cfg: &ClientConfig) -> String {
    if !cfg.server_url_cache.is_empty() {
        return cfg.server_url_cache.clone();
    }
    eprintln!("error: no server URL configured, please re-register with --server-url");
    std::process::exit(1);
}

#[cfg(test)]
mod tail_lines_tests {
    use super::tail_lines;

    #[test]
    fn returns_last_n_lines_with_crlf_trimmed() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("autostart.log");
        std::fs::write(&path, "a\r\n\r\nb\r\nc\r\nd\r\n").unwrap();
        assert_eq!(tail_lines(&path, 2).unwrap(), "c\nd");
        assert_eq!(tail_lines(&path, 10).unwrap(), "a\nb\nc\nd");
    }

    #[test]
    fn none_for_missing_empty_or_non_utf8() {
        let temp = tempfile::TempDir::new().unwrap();
        assert_eq!(tail_lines(&temp.path().join("nope"), 4), None);

        let empty = temp.path().join("empty.log");
        std::fs::write(&empty, "").unwrap();
        assert_eq!(tail_lines(&empty, 4), None);

        let binary = temp.path().join("binary.log");
        std::fs::write(&binary, [0xff, 0xfe, 0x00]).unwrap();
        assert_eq!(tail_lines(&binary, 4), None);
    }
}

#[cfg(test)]
mod release_host_arg_tests {
    use super::normalize_release_host_value;

    #[test]
    fn trims_trailing_slash_and_surrounding_whitespace() {
        assert_eq!(
            normalize_release_host_value(
                "https://github.com/oh-my-term/release-omtc/releases/latest/download/"
            )
            .unwrap(),
            "https://github.com/oh-my-term/release-omtc/releases/latest/download"
        );
        assert_eq!(
            normalize_release_host_value("  https://dl.example.com/omt  ").unwrap(),
            "https://dl.example.com/omt"
        );
    }

    #[test]
    fn accepts_loopback_http_for_dev_rigs() {
        assert_eq!(
            normalize_release_host_value("http://localhost:8080/").unwrap(),
            "http://localhost:8080"
        );
    }

    #[test]
    fn rejects_non_https_and_lookalike_loopback() {
        assert!(normalize_release_host_value("http://dl.example.com").is_err());
        // must not pass the loopback check on a parsed-host lookalike.
        assert!(normalize_release_host_value("http://127.0.0.1.example.com").is_err());
        assert!(normalize_release_host_value("dl.example.com/omt").is_err());
        assert!(normalize_release_host_value("https://").is_err());
    }
}

#[cfg(test)]
mod persisted_release_host_tests {
    use super::persisted_release_host;

    /// Regression guard for the snapshot rule: an env-only run must not
    /// write a channel into client.conf.
    #[test]
    fn env_value_is_never_persisted() {
        let env = Some("https://mirror.example.com/omt".to_string());
        assert_eq!(persisted_release_host(env.clone(), None), None);
        assert_eq!(
            persisted_release_host(env, Some("https://recorded.example.com/omt".into())),
            Some("https://recorded.example.com/omt".to_string())
        );
        // No env in play: the recorded channel survives untouched.
        assert_eq!(
            persisted_release_host(None, Some("https://recorded.example.com/omt".into())),
            Some("https://recorded.example.com/omt".to_string())
        );
        // A blank disk value is "unset", not a channel.
        assert_eq!(persisted_release_host(None, Some("   ".to_string())), None);
    }
}

#[cfg(test)]
mod restore_registered_identity_tests {
    use super::restore_registered_identity;
    use omtc_lib::config::ClientConfig;

    fn registered() -> ClientConfig {
        ClientConfig {
            device_id: "0011223344556677".into(),
            device_token: "tok".into(),
            server_url_cache: "https://omts.example:6443".into(),
            ..ClientConfig::default()
        }
    }

    /// 2026-09-20 incident (mac takeover with SC_SERVER_URL=<release
    /// channel>): the disk identity must win over a set env value, or one
    /// run permanently re-points the device.
    #[test]
    fn disk_identity_wins_over_env() {
        let mut cfg = ClientConfig {
            device_id: String::new(),
            device_token: String::new(),
            server_url_cache: "https://gitee.com/oh-my-term/release-omtc/releases/download/latest"
                .into(),
            ..ClientConfig::default()
        };
        restore_registered_identity(&mut cfg, Some(registered()));
        assert_eq!(cfg.device_id, "0011223344556677");
        assert_eq!(cfg.device_token, "tok");
        assert_eq!(cfg.server_url_cache, "https://omts.example:6443");
    }

    /// Fresh bootstrap (no client.conf): the env values ARE the
    /// registration and must survive into the persisted snapshot.
    #[test]
    fn env_identity_persists_when_no_disk_config() {
        let mut cfg = ClientConfig {
            device_id: "dev1".into(),
            device_token: "tok".into(),
            server_url_cache: "https://omts.example:6443".into(),
            ..ClientConfig::default()
        };
        restore_registered_identity(&mut cfg, None);
        assert_eq!(cfg.device_id, "dev1");
        assert_eq!(cfg.server_url_cache, "https://omts.example:6443");
    }

    /// A partial env run (only SC_SERVER_URL set — SC_DEVICE_ID/TOKEN empty)
    /// must not blank the recorded credentials.
    #[test]
    fn partial_env_run_does_not_blank_credentials() {
        let mut cfg = ClientConfig {
            device_id: String::new(),
            device_token: String::new(),
            server_url_cache: "https://other.example".into(),
            ..ClientConfig::default()
        };
        restore_registered_identity(&mut cfg, Some(registered()));
        assert_eq!(cfg.device_id, "0011223344556677");
        assert_eq!(cfg.device_token, "tok");
        assert_eq!(cfg.server_url_cache, "https://omts.example:6443");
    }

    /// A disk config with blanks (unregistered) lets the env side fill them.
    #[test]
    fn env_fills_blank_disk_fields() {
        let mut cfg = ClientConfig {
            device_id: "from-env".into(),
            device_token: "env-tok".into(),
            server_url_cache: "https://env.example".into(),
            ..ClientConfig::default()
        };
        restore_registered_identity(
            &mut cfg,
            Some(ClientConfig {
                server_url_cache: "   ".into(),
                ..ClientConfig::default()
            }),
        );
        assert_eq!(cfg.device_id, "from-env");
        assert_eq!(cfg.server_url_cache, "https://env.example");
    }
}

#[cfg(test)]
mod f2_tests {
    use super::*;
    use base64::Engine;

    fn valid_pin() -> String {
        STANDARD.encode([7u8; 32])
    }
    fn other_valid_pin() -> String {
        STANDARD.encode([9u8; 32])
    }

    // F-2a: an already-recorded (valid) anchor wins over any env value —
    // one injected `omtc start` environment cannot re-pin upgrades.
    #[test]
    fn disk_anchor_wins_over_env() {
        let (pin, warning) =
            persisted_release_pubkey(Some(other_valid_pin()), Some(valid_pin()), true).unwrap();
        assert_eq!(pin.as_deref(), Some(valid_pin().as_str()));
        // Conflicting env pin is REPORTED (rotation leftover), not silent.
        let w = warning.expect("conflict must warn");
        assert!(w.contains("disagrees"), "got: {w}");
        // Full 8-byte (16 hex char) fingerprints, env and disk in order.
        assert!(w.contains("env 0909090909090909"), "got: {w}");
        assert!(w.contains("disk 0707070707070707"), "got: {w}");
    }

    // F-2a: an invalid env value must not persist (and must not exit —
    // it is simply discarded when a disk anchor exists, ignored when not).
    #[test]
    fn invalid_env_pin_never_persists() {
        let (pin, warning) =
            persisted_release_pubkey(Some("not-base64!!".into()), Some(valid_pin()), true).unwrap();
        assert_eq!(pin.as_deref(), Some(valid_pin().as_str()));
        assert!(
            warning.is_none(),
            "invalid env spelling is discarded, not a conflict"
        );
        assert_eq!(
            persisted_release_pubkey(Some("short".into()), None, false)
                .unwrap()
                .0,
            None
        );
        // decodes but wrong length
        assert_eq!(
            persisted_release_pubkey(Some(STANDARD.encode([1u8; 31])), None, false)
                .unwrap()
                .0,
            None
        );
    }

    // F-2a: a truly UNREGISTERED device (no disk anchor) may persist the
    // env pin (deliberate difference from persisted_release_host).
    #[test]
    fn fresh_bootstrap_env_pin_persists() {
        let pin = valid_pin();
        assert_eq!(
            persisted_release_pubkey(Some(pin.clone()), None, false)
                .unwrap()
                .0,
            Some(pin)
        );
        // blank disk value counts as absent
        assert_eq!(
            persisted_release_pubkey(Some(valid_pin()), Some("  ".into()), false)
                .unwrap()
                .0,
            Some(valid_pin())
        );
    }

    // F-2a (codex18 P2-1): a REGISTERED device without an anchor (e.g.
    // after `omtc re-register` wipes the pin but keeps the identity) must
    // NOT get a pin from one env run — only a trusted installer sets pins
    // on registered devices.
    #[test]
    fn registered_device_without_pin_rejects_env() {
        assert_eq!(
            persisted_release_pubkey(Some(valid_pin()), None, true)
                .unwrap()
                .0,
            None
        );
        assert_eq!(
            persisted_release_pubkey(Some(valid_pin()), Some("  ".into()), true)
                .unwrap()
                .0,
            None
        );
    }

    // F-2a (codex18 P2-2): a corrupted disk anchor is an ERROR (the caller
    // must stop without saving), never a silent erase + env fallback.
    #[test]
    fn invalid_disk_anchor_is_an_error_not_a_silent_erase() {
        assert!(persisted_release_pubkey(Some(valid_pin()), Some("corrupt".into()), true).is_err());
    }

    // F-2a wiring helper: missing file = blank disk; existing-but-unreadable
    // is an error, never "blank".
    #[test]
    fn read_disk_config_distinguishes_missing_from_unreadable() {
        let tmp = tempfile::TempDir::new().unwrap();
        let missing = tmp.path().join("none.conf");
        assert!(read_disk_config(&missing).unwrap().is_none());

        let corrupt = tmp.path().join("corrupt.conf");
        // ClientConfig::load tolerates unknown lines, so make the read
        // itself fail: a directory at the config path.
        std::fs::create_dir(&corrupt).unwrap();
        assert!(read_disk_config(&corrupt).is_err());
    }

    // F-2 follow-up (codex audit review): an env pin that decodes to the
    // SAME key bytes as the recorded anchor is not a conflict — no warning.
    // Whitespace differences are trimmed before the byte comparison, so a
    // unit file with a wrapped/indented value does not false-alarm.
    #[test]
    fn same_key_bytes_no_conflict_warning() {
        let (_, warning) =
            persisted_release_pubkey(Some(valid_pin()), Some(valid_pin()), true).unwrap();
        assert!(warning.is_none());

        let padded = format!("  {}\n", valid_pin());
        let (_, warning) = persisted_release_pubkey(Some(padded), Some(valid_pin()), true).unwrap();
        assert!(warning.is_none());
    }

    // Keys sharing their first 8 bytes (identical fingerprints) still
    // conflict — the comparison covers all 32 bytes (codex r2).
    #[test]
    fn shared_fingerprint_still_conflicts() {
        let mut tail = [7u8; 32];
        tail[8..].fill(9);
        let (_, warning) =
            persisted_release_pubkey(Some(STANDARD.encode(tail)), Some(valid_pin()), true).unwrap();
        let w = warning.expect("must warn");
        assert!(w.contains("disagrees"), "got: {w}");
    }

    // The disk-config boot path (no SC_* config env at all, only the
    // pubkey leftover) uses the same helper: missing/blank env is silent,
    // a valid disagreeing env warns (codex r2 — the SC_SERVER_URL gate
    // must not hide the leftover).
    #[test]
    fn disk_boot_path_conflict_helper() {
        assert_eq!(env_pin_conflict_warning(None, Some(&valid_pin())), None);
        assert_eq!(
            env_pin_conflict_warning(Some("   "), Some(&valid_pin())),
            None
        );
        assert_eq!(
            env_pin_conflict_warning(Some(&valid_pin()), Some(&valid_pin())),
            None
        );
        let w = env_pin_conflict_warning(Some(&other_valid_pin()), Some(&valid_pin()))
            .expect("leftover env must warn on disk boot");
        assert!(w.contains("disagrees"), "got: {w}");
        // Corrupt/absent disk pin: the merge path owns that error; the
        // read-only helper stays silent.
        assert_eq!(
            env_pin_conflict_warning(Some(&other_valid_pin()), Some("corrupt")),
            None
        );
        assert_eq!(
            env_pin_conflict_warning(Some(&other_valid_pin()), None),
            None
        );
    }
}

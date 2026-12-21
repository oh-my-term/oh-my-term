use omtc_lib::config::ClientConfig;

use crate::cli_util::{normalize_release_host_arg, validate_release_pubkey_b64};

// ---------------------------------------------------------------------------
// init (persistent Bootstrap Commit)
// ---------------------------------------------------------------------------

pub(crate) async fn cmd_init(args: &[String]) {
    use omt_common::identity_signature::{IdentityPublicKey, IdentitySignatureAlgorithm};
    use omtc_lib::bootstrap_commit::{bootstrap_commit_path_for, load_or_create_bootstrap_commit};
    use omtc_lib::bootstrap_trust::{compute_bootstrap_trust_code, format_bootstrap_trust_code};

    // Parse flags:
    //   --release-pubkey <b64> Ed25519 release pubkey (44-char base64, decoding
    //                          to exactly 32 bytes). Recorded in
    //                          ~/.omt/client.conf as the self-update trust
    //                          anchor. Required unless --bootstrap-only is set.
    //                          The canonical install.sh rendered by the release
    //                          host supplies this flag automatically.
    //   --release-host <url>   Upgrade-channel base URL (gitea#14) — the flat
    //                          asset directory this installer rendered from
    //                          (GitHub releases by default). Recorded in
    //                          ~/.omt/client.conf so `omtc upgrade` uses the
    //                          same channel it was installed from. Ignored
    //                          with --bootstrap-only (same rule as the
    //                          release pubkey: that mode touches no release
    //                          trust).
    //   --bootstrap-only       Only create/display bootstrap trust values; skip
    //                          release-pubkey persistence. Used after setup-token
    //                          register already recorded the release pubkey.
    let mut release_pubkey_b64: Option<String> = None;
    // Raw value: validation is deferred until we know the mode, mirroring
    // --release-pubkey (a --bootstrap-only run never validates or records it).
    let mut release_host_raw: Option<String> = None;
    let mut bootstrap_only = false;
    let mut identity_path: Option<std::path::PathBuf> = None;
    let mut identity_algorithm = None;
    let mut force = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--release-pubkey" if i + 1 < args.len() => {
                release_pubkey_b64 = Some(args[i + 1].clone());
                i += 2;
            }
            "--release-host" if i + 1 < args.len() => {
                release_host_raw = Some(args[i + 1].clone());
                i += 2;
            }
            "--release-host" => {
                eprintln!("omtc init: --release-host requires a URL");
                std::process::exit(2);
            }
            "--bootstrap-only" => {
                bootstrap_only = true;
                i += 1;
            }
            "--identity" if i + 1 < args.len() => {
                identity_path = Some(std::path::PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--identity" => {
                eprintln!("omtc init: --identity requires a private-key path");
                std::process::exit(2);
            }
            "--identity-algorithm" => {
                identity_algorithm = Some(match args.get(i + 1).map(String::as_str) {
                    Some("ed25519") => IdentitySignatureAlgorithm::Ed25519,
                    Some("p384") => IdentitySignatureAlgorithm::EcdsaP384Sha384,
                    _ => {
                        eprintln!("omtc init: --identity-algorithm requires ed25519 or p384");
                        std::process::exit(2);
                    }
                });
                i += 2;
            }
            "--force" | "-f" => {
                force = true;
                i += 1;
            }
            _ => i += 1,
        }
    }

    // Validate --release-pubkey when recording release trust. Skipped in
    // --bootstrap-only mode because setup-token register has already recorded
    // the release pubkey.
    let release_host = if bootstrap_only {
        if release_host_raw.is_some() {
            eprintln!(
                "omtc init: --bootstrap-only ignores --release-host (bootstrap-only \
                 skips release-trust persistence by design; pass --release-host to \
                 the `omtc register` that recorded the release pubkey)."
            );
        }
        None
    } else {
        release_host_raw.map(|v| normalize_release_host_arg("--release-host", &v))
    };
    let release_pubkey_b64 = if bootstrap_only {
        if release_pubkey_b64.is_some() {
            eprintln!(
                "omtc init: --bootstrap-only ignores --release-pubkey (bootstrap-only \
                 skips release-pubkey persistence by design)."
            );
        }
        None
    } else {
        let val = match release_pubkey_b64 {
            Some(s) => s,
            None => {
                eprintln!(
                    "omtc init: missing --release-pubkey <base64>\n\
                     \n\
                     The release pubkey is the self-update trust anchor. Each private\n\
                     deployment has its own keypair — the install.sh rendered by your\n\
                     release host supplies this flag automatically. If you are running\n\
                     `omtc init` by hand, get the base64 from the release host's\n\
                     install.sh (the `OMT_RELEASE_PUBKEY_B64=\"...\"` line).\n\
                     \n\
                     If you only need the Bootstrap Commit and do NOT\n\
                     want to record a self-update key, pass --bootstrap-only instead."
                );
                std::process::exit(2);
            }
        };
        validate_release_pubkey_b64("--release-pubkey", &val);
        Some(val)
    };

    // Load the same SSH identity used by `omtc terminal`. The trust code must
    // describe the key placed in AUTH_REPLY.pubkey_raw; a separate bootstrap
    // identity would print a valid-looking code that can never match the live
    // handshake.
    let identity_key = match omtc_lib::identity::load_or_init_runtime_identity_with_algorithm(
        identity_path.as_deref(),
        identity_algorithm,
    ) {
        Ok(key) => key,
        Err(e) => {
            eprintln!("Error: cannot read omtc SSH identity key: {e}");
            std::process::exit(1);
        }
    };
    let pubkey = match omtc_lib::identity::public_key(&identity_key) {
        Ok(key) => key,
        Err(error) => {
            eprintln!("Error: cannot validate device identity key: {error}");
            std::process::exit(1);
        }
    };

    let commit_path = bootstrap_commit_path_for(pubkey.algorithm());
    let commit = match load_or_create_bootstrap_commit(&commit_path, &pubkey.to_bytes(), force) {
        Ok(commit) => commit,
        Err(error) => {
            eprintln!("Error: cannot create device fingerprint: {error}");
            std::process::exit(1);
        }
    };
    let commit_hex = hex::encode(commit);

    // Persist release pubkey into ~/.omt/client.conf. Pre-existing client.conf
    // fields (device_id, device_token, etc.) are preserved. Skipped in
    // --bootstrap-only mode: setup-token register already recorded the release
    // pubkey, and we leave whatever client.conf already has untouched.
    if release_pubkey_b64.is_some() || release_host.is_some() {
        let config_path = ClientConfig::default_config_path();
        // Only a missing file may initialize; an existing-but-unreadable
        // config must not be rewritten from defaults (F-2 slow batch).
        let mut cfg = match ClientConfig::load_or_absent(&config_path) {
            Ok(c) => c,
            Err(e) => {
                eprintln!(
                    "Error: refusing to rewrite {}: {e} (repair or remove the file, or rerun without --release-pubkey/--release-host)",
                    config_path.display()
                );
                std::process::exit(1);
            }
        };
        if let Some(release_pubkey_b64) = release_pubkey_b64.as_deref() {
            cfg.release_pubkey_b64 = Some(release_pubkey_b64.to_string());
        }
        if let Some(release_host) = release_host.as_deref() {
            cfg.release_host = Some(release_host.to_string());
        }
        if let Err(e) = cfg.save(&config_path) {
            eprintln!(
                "Error: failed to persist release trust to {}: {e}",
                config_path.display()
            );
            std::process::exit(1);
        }
    }

    use std::io::IsTerminal;
    let is_tty = std::io::stdout().is_terminal();

    println!("Bootstrap setup complete.");
    println!();
    if let Some(release_host) = release_host.as_deref() {
        println!("  Upgrade channel: {release_host}");
        println!();
    }
    println!("  Enter this value in omta when the device first connects:");
    println!();
    if is_tty {
        println!("    Device Fingerprint: \x1b[1;32m{commit_hex}\x1b[0m");
    } else {
        println!("    Device Fingerprint: {commit_hex}");
    }
    println!();
    println!("  Stored at: {}", commit_path.display());
    println!("  Re-running init preserves it; pass --force only when rotating it.");
    if let IdentityPublicKey::Ed25519(key) = pubkey {
        let trust_code = compute_bootstrap_trust_code(&key.to_bytes());
        println!();
        println!("  Compatibility value for omta 3.44.1 and earlier:");
        println!(
            "    Identity trust code: {}",
            format_bootstrap_trust_code(&trust_code)
        );
    }
}

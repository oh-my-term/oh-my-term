use omtc_lib::config::ClientConfig;

// ---------------------------------------------------------------------------
// re-register
// ---------------------------------------------------------------------------

/// Erase ONLY `release_pubkey_b64` from `~/.omt/client.conf`. All other config
/// (device_id, device_token, server_url_cache) is preserved so the device
/// stays logged in.
///
/// After this, rerun a trusted installer to set the release trust anchor.
pub(crate) async fn cmd_re_register() {
    let config_path = ClientConfig::default_config_path();
    let mut cfg = match ClientConfig::load(&config_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!(
                "omtc re-register: could not read {}: {e}",
                config_path.display()
            );
            std::process::exit(1);
        }
    };
    if cfg.release_pubkey_b64.is_none() {
        println!(
            "omtc re-register: release_pubkey_b64 already absent from {}.",
            config_path.display()
        );
    } else {
        cfg.release_pubkey_b64 = None;
        if let Err(e) = cfg.save(&config_path) {
            eprintln!(
                "omtc re-register: could not write {}: {e}",
                config_path.display()
            );
            std::process::exit(1);
        }
        println!(
            "omtc re-register: erased release_pubkey_b64 from {}.",
            config_path.display()
        );
    }
    println!();
    println!("Next step — rerun the trusted installer to set the release trust anchor.");
    println!();
    println!(
        "(the installer supplies the new pubkey via `omtc register --release-pubkey <b64>` \
         or `omtc init --release-pubkey <b64>`.)"
    );
}

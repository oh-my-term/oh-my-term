//! `omtc passwd` — set/clear the device password (gitea#9, OPAQUE since
//! gitea#25).
//!
//! The password is a fast-auth fallback for a NEW omta connecting to this
//! device without going through the authorized_keys ceremony. It is an
//! authorization factor only; it never derives session keys. Enrolling runs
//! the full OPAQUE registration locally (the record + the per-device setup
//! land in `~/.omt/passwd` + `~/.omt/pake-setup`, both 0600) — the file's
//! existence is the switch, so `--clear` deletes both and re-running the
//! command re-registers (a password change).

use omtc_lib::pake;
use zeroize::Zeroize;

/// Prompt for the password twice without echo and run the local OPAQUE
/// registration (record bound to this device's identity key).
fn cmd_passwd_set() -> anyhow::Result<()> {
    let read = |prompt: &str| -> anyhow::Result<String> {
        match rpassword::prompt_password(prompt) {
            Ok(p) => Ok(p),
            // No TTY (or EOF): refuse instead of hashing an empty string.
            Err(e) => anyhow::bail!("cannot read password from terminal: {e}"),
        }
    };
    let mut first = read("Enter new device password: ")?;
    let mut second = read("Re-enter device password: ")?;
    if first != second {
        first.zeroize();
        second.zeroize();
        anyhow::bail!("passwords do not match — nothing written");
    }
    second.zeroize();
    // Registration identifiers bind the record to THIS device's identity
    // key — the same bytes every login must present.
    let identity =
        omtc_lib::identity::load_or_init_runtime_identity(None).map_err(anyhow::Error::msg)?;
    let device_id = omtc_lib::identity::public_key(&identity)
        .map_err(anyhow::Error::msg)?
        .to_bytes();
    let path = pake::set_password_at(
        &pake::setup_path(),
        &pake::passwd_path(),
        &device_id,
        &mut first,
    )
    .map_err(anyhow::Error::msg)?;
    first.zeroize();
    println!("device password set: {}", path.display());
    println!("password auth is now ENABLED (OPAQUE) — new omta clients can connect with it.");
    println!("turn it off with: omtc passwd --clear");
    Ok(())
}

/// `omtc passwd --clear` — delete the record AND the setup (the off switch).
fn cmd_passwd_clear() -> anyhow::Result<()> {
    match pake::clear_at(&pake::setup_path(), &pake::passwd_path()).map_err(anyhow::Error::msg)? {
        true => println!("device password cleared — password auth is now DISABLED"),
        false => println!("password auth was already disabled (no passwd file)"),
    }
    Ok(())
}

pub fn cmd_passwd(args: &[String]) {
    let result = match args {
        [] => cmd_passwd_set(),
        [flag] if flag == "--clear" => cmd_passwd_clear(),
        _ => {
            eprintln!("usage: omtc passwd [--clear]");
            std::process::exit(1);
        }
    };
    if let Err(e) = result {
        eprintln!("omtc passwd: {e}");
        std::process::exit(1);
    }
}

//! Runtime device identity selection for omtc.
//!
//! The application-owned 32-byte seed at `$HOME/.omt/identity.ed25519` IS the
//! device identity: once the file exists it is loaded as-is and `~/.ssh` is
//! never consulted again. Re-resolving discovery on every start let a
//! later-appearing (or replaced) SSH key silently switch the handshake
//! identity, which trips every browser's TOFU pin into a permanent
//! impersonation warning. When the file does not exist yet, omtc adopts an
//! existing passphrase-less `~/.ssh/id_ed25519` (preserving the identity of
//! SSH-discovery-era installs) or mints a fresh seed. Both `omtc init` and
//! `omtc terminal` call this module, so the displayed trust code always covers
//! the public key sent in `AUTH_REPLY.pubkey_raw`.

use ed25519_dalek::SigningKey;
use fs2::FileExt;
use omt_common::identity_signature::{IdentityPublicKey, IdentitySignatureAlgorithm};
use rand_core::OsRng;
use ssh_key::PrivateKey;
use ssh_key::private::{EcdsaKeypair, Ed25519Keypair, KeypairData};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

pub fn app_identity_path() -> PathBuf {
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_default();
    PathBuf::from(home).join(".omt").join("identity.ed25519")
}

/// SSH-style SHA256 fingerprint (`SHA256:...`) matching AUTH_REPLY.pubkey.
pub fn sha256_fingerprint(identity: &PrivateKey) -> String {
    identity
        .public_key()
        .fingerprint(ssh_key::HashAlg::Sha256)
        .to_string()
}

/// Validate both halves of an imported or persisted identity before use.
pub fn public_key(identity: &PrivateKey) -> Result<IdentityPublicKey, String> {
    use ssh_key::public::{EcdsaPublicKey, KeyData};
    match (identity.key_data(), identity.public_key().key_data()) {
        (KeypairData::Ed25519(pair), KeyData::Ed25519(public)) => {
            let key = SigningKey::from_bytes(pair.private.as_ref()).verifying_key();
            if key.to_bytes() != public.0 || key.to_bytes() != pair.public.0 {
                return Err("Ed25519 public key does not match its private key".into());
            }
            Ok(IdentityPublicKey::Ed25519(key))
        }
        (
            KeypairData::Ecdsa(EcdsaKeypair::NistP384 { private, public }),
            KeyData::Ecdsa(EcdsaPublicKey::NistP384(outer)),
        ) => {
            let signing = p384::ecdsa::SigningKey::from_slice(private.as_ref())
                .map_err(|_| "invalid P-384 signing key")?;
            let key = signing.verifying_key();
            if key.to_encoded_point(false) != *public || public != outer {
                return Err("P-384 public key does not match its private key".into());
            }
            Ok(IdentityPublicKey::EcdsaP384Sha384(*key))
        }
        _ => Err("device identity must be an unencrypted Ed25519 or ECDSA P-384 key".into()),
    }
}

pub(crate) fn sign(identity: &PrivateKey, message: &[u8]) -> Result<Vec<u8>, String> {
    use ed25519_dalek::Signer;
    match identity.key_data() {
        KeypairData::Ed25519(pair) => Ok(SigningKey::from_bytes(pair.private.as_ref())
            .sign(message)
            .to_bytes()
            .to_vec()),
        KeypairData::Ecdsa(EcdsaKeypair::NistP384 { private, .. }) => {
            let signing = p384::ecdsa::SigningKey::from_slice(private.as_ref())
                .map_err(|_| "invalid P-384 signing key")?;
            let signature: p384::ecdsa::Signature = signing.sign(message);
            Ok(signature.to_bytes().to_vec())
        }
        _ => Err("unsupported device identity".into()),
    }
}

/// Select the identity used by the live omtc handshake.
///
/// An explicit override is authoritative. Otherwise the app-owned seed file is
/// the single source of truth: missing keys are adopted from a passphrase-less
/// default SSH Ed25519 key (one-time copy) or freshly minted — and once the
/// file exists, nothing on disk can change the identity behind omtc's back.
pub fn load_or_init_runtime_identity(
    identity_override: Option<&Path>,
) -> Result<PrivateKey, String> {
    load_or_init_runtime_identity_with_algorithm(identity_override, None)
}

pub fn load_or_init_runtime_identity_with_algorithm(
    identity_override: Option<&Path>,
    requested: Option<IdentitySignatureAlgorithm>,
) -> Result<PrivateKey, String> {
    if let Some(path) = identity_override {
        let key = crate::ssh_keys::discover_identity_key(Some(path)).map_err(|e| e.to_string())?;
        check_requested(&key, requested)?;
        return Ok(key);
    }

    let app_path = app_identity_path();
    let p384_path = app_path.with_file_name("identity.p384");
    let parent = app_path
        .parent()
        .ok_or("identity has no parent directory")?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    // init, register and autostart can all begin first-use selection. Hold a
    // single lock while deciding the algorithm and publishing the key.
    let mut open = fs::OpenOptions::new();
    open.create(true).read(true).write(true).truncate(false);
    #[cfg(unix)]
    open.mode(0o600);
    let lock = open
        .open(parent.join("identity.lock"))
        .map_err(|e| e.to_string())?;
    FileExt::lock_exclusive(&lock).map_err(|e| e.to_string())?;
    let ed_exists = app_path.try_exists().map_err(|e| e.to_string())?;
    let p384_exists = p384_path.try_exists().map_err(|e| e.to_string())?;
    let key = match (ed_exists, p384_exists, requested) {
        (true, true, _) => {
            return Err(
                "both application identity files exist; select one explicitly with --identity"
                    .into(),
            );
        }
        (true, false, _) => load_or_init_app_identity_at(&app_path),
        (false, true, _) => load_p384_identity(&p384_path),
        (false, false, Some(IdentitySignatureAlgorithm::EcdsaP384Sha384)) => {
            mint_p384_identity(&p384_path)
        }
        (false, false, preference) => match adoptable_ssh_seed() {
            Some(seed) => {
                write_seed_file(&app_path, &seed).map_err(|e| e.to_string())?;
                tracing::info!("adopted SSH identity key into {}", app_path.display());
                private_key_from_seed(seed)
            }
            None if preference == Some(IdentitySignatureAlgorithm::Ed25519) => {
                mint_app_identity(&app_path)
            }
            None => mint_p384_identity(&p384_path),
        },
    }
    .map_err(|e| e.to_string())?;
    check_requested(&key, requested)?;
    Ok(key)
}

fn check_requested(
    key: &PrivateKey,
    requested: Option<IdentitySignatureAlgorithm>,
) -> Result<(), String> {
    let public = public_key(key)?;
    if requested.is_some_and(|requested| public.algorithm() != requested) {
        return Err("the persisted identity uses a different algorithm; use --identity to select a separate key".into());
    }
    Ok(())
}

fn load_p384_identity(path: &Path) -> io::Result<PrivateKey> {
    let secret = Zeroizing::new(fs::read(path)?);
    if secret.len() != 48 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "P-384 identity must contain 48 bytes",
        ));
    }
    let key = p384::SecretKey::from_slice(&secret)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid P-384 identity"))?;
    ssh_key_from_p384(key)
}

fn mint_p384_identity(path: &Path) -> io::Result<PrivateKey> {
    let secret = p384::SecretKey::random(&mut OsRng);
    let mut bytes = Zeroizing::new([0u8; 48]);
    bytes.copy_from_slice(&secret.to_bytes());
    write_seed_file(path, bytes.as_ref())?;
    ssh_key_from_p384(secret)
}

fn ssh_key_from_p384(secret: p384::SecretKey) -> io::Result<PrivateKey> {
    use p384::elliptic_curve::sec1::ToEncodedPoint;
    let public = secret.public_key().to_encoded_point(false);
    let keypair = EcdsaKeypair::NistP384 {
        public,
        private: secret.into(),
    };
    PrivateKey::new(KeypairData::Ecdsa(keypair), "oh-my-term")
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Extract the seed of a passphrase-less default SSH Ed25519 key, if one
/// exists. Any other state on disk (missing, encrypted, unparseable,
/// non-Ed25519) yields `None` and a fresh identity is minted instead.
fn adoptable_ssh_seed() -> Option<[u8; 32]> {
    let path = crate::ssh_keys::home_ssh_dir().join("id_ed25519");
    let key = PrivateKey::read_openssh_file(&path).ok()?;
    if key.is_encrypted() {
        return None;
    }
    match key.key_data() {
        KeypairData::Ed25519(kp) => Some(*kp.private.as_ref()),
        _ => None,
    }
}

fn private_key_from_seed(seed: [u8; 32]) -> Result<PrivateKey, io::Error> {
    let signing = SigningKey::from_bytes(&seed);
    let keypair = Ed25519Keypair::from(signing);
    PrivateKey::new(KeypairData::Ed25519(keypair), "oh-my-term")
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

fn load_or_init_app_identity_at(path: &Path) -> io::Result<PrivateKey> {
    match fs::read(path) {
        Ok(seed) if seed.len() == 32 => {
            let mut bytes = [0u8; 32];
            bytes.copy_from_slice(&seed);
            private_key_from_seed(bytes)
        }
        Ok(seed) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "identity seed at {} has invalid length: {} (expected 32)",
                path.display(),
                seed.len()
            ),
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => mint_app_identity(path),
        Err(e) => Err(e),
    }
}

fn mint_app_identity(path: &Path) -> io::Result<PrivateKey> {
    let seed = SigningKey::generate(&mut OsRng).to_bytes();
    write_seed_file(path, &seed)?;
    private_key_from_seed(seed)
}

/// Persist a seed as the app identity file (0600, parent 0700). Fails
/// with `AlreadyExists` if the file is already there — never overwrite.
fn write_seed_file(path: &Path, seed: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    #[cfg(unix)]
    fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
    let mut staged = tempfile::Builder::new()
        .prefix(".identity-")
        .tempfile_in(parent)?;
    staged.write_all(seed)?;
    staged.as_file().sync_all()?;
    staged.persist_noclobber(path).map_err(|e| e.error)?;
    #[cfg(unix)]
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ssh_key::LineEnding;
    use tempfile::TempDir;

    fn make_ed25519_key() -> PrivateKey {
        let keypair = Ed25519Keypair::random(&mut OsRng);
        PrivateKey::new(KeypairData::Ed25519(keypair), "test").expect("create key")
    }

    fn write_ssh_key(dir: &Path, key: &PrivateKey) {
        let ssh_dir = dir.join(".ssh");
        fs::create_dir_all(&ssh_dir).unwrap();
        key.write_openssh_file(&ssh_dir.join("id_ed25519"), LineEnding::LF)
            .unwrap();
    }

    /// Load the runtime identity with HOME pointed at `home`.
    fn load_with_home(home: &Path) -> Result<PrivateKey, String> {
        temp_env::with_var("HOME", Some(home), || {
            load_or_init_runtime_identity_with_algorithm(
                None,
                Some(IdentitySignatureAlgorithm::Ed25519),
            )
        })
    }

    #[test]
    fn fresh_device_persists_p384_without_replacing_an_existing_identity() {
        let home = TempDir::new().unwrap();
        temp_env::with_var("HOME", Some(home.path()), || {
            let private = load_or_init_runtime_identity(None).unwrap();
            let first = public_key(&private).unwrap();
            assert_eq!(
                first.algorithm(),
                IdentitySignatureAlgorithm::EcdsaP384Sha384
            );
            assert!(home.path().join(".omt/identity.p384").exists());
            write_ssh_key(home.path(), &make_ed25519_key());
            let again = public_key(&load_or_init_runtime_identity(None).unwrap()).unwrap();
            assert_eq!(again.to_bytes(), first.to_bytes());
            assert!(
                load_or_init_runtime_identity_with_algorithm(
                    None,
                    Some(IdentitySignatureAlgorithm::Ed25519)
                )
                .is_err()
            );
        });
    }

    #[test]
    fn app_identity_is_stable() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("identity.ed25519");
        let first = load_or_init_app_identity_at(&path).unwrap();
        let second = load_or_init_app_identity_at(&path).unwrap();
        assert_eq!(
            crate::ssh_keys::ed25519_pubkey_raw(&first),
            crate::ssh_keys::ed25519_pubkey_raw(&second)
        );
    }

    #[test]
    fn bad_seed_length_fails_closed() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("identity.ed25519");
        fs::write(&path, [0u8; 16]).unwrap();
        assert_eq!(
            load_or_init_app_identity_at(&path).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[cfg(unix)]
    #[test]
    fn new_seed_is_private() {
        use std::os::unix::fs::MetadataExt;
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("identity.ed25519");
        load_or_init_app_identity_at(&path).unwrap();
        assert_eq!(fs::metadata(path).unwrap().mode() & 0o777, 0o600);
    }

    // ── adoption semantics (identity-drift incident regression) ────────────

    #[test]
    fn adopts_existing_ssh_key_once() {
        let home = TempDir::new().unwrap();
        let ssh_key = make_ed25519_key();
        write_ssh_key(home.path(), &ssh_key);

        let adopted = load_with_home(home.path()).unwrap();
        assert_eq!(
            crate::ssh_keys::ed25519_pubkey_raw(&adopted),
            crate::ssh_keys::ed25519_pubkey_raw(&ssh_key),
            "adoption must preserve the SSH-discovery-era identity"
        );
        assert!(app_identity_path_in(home.path()).exists());

        // After adoption the app file is the identity: deleting or replacing
        // the SSH key must not change it again.
        fs::remove_file(home.path().join(".ssh").join("id_ed25519")).unwrap();
        let after = load_with_home(home.path()).unwrap();
        assert_eq!(
            crate::ssh_keys::ed25519_pubkey_raw(&after),
            crate::ssh_keys::ed25519_pubkey_raw(&ssh_key),
            "post-adoption, ~/.ssh must no longer influence the identity"
        );
    }

    #[test]
    fn existing_app_identity_wins_over_ssh_key() {
        let home = TempDir::new().unwrap();
        let existing = load_with_home(home.path()).unwrap(); // mints app identity
        let ssh_key = make_ed25519_key();
        write_ssh_key(home.path(), &ssh_key);

        let loaded = load_with_home(home.path()).unwrap();
        assert_eq!(
            crate::ssh_keys::ed25519_pubkey_raw(&loaded),
            crate::ssh_keys::ed25519_pubkey_raw(&existing)
        );
        assert_ne!(
            crate::ssh_keys::ed25519_pubkey_raw(&loaded),
            crate::ssh_keys::ed25519_pubkey_raw(&ssh_key),
            "a later-appearing SSH key must never shadow the app identity"
        );
    }

    #[test]
    fn corrupt_app_identity_fails_closed_even_with_ssh_key() {
        let home = TempDir::new().unwrap();
        load_with_home(home.path()).unwrap(); // mint, then corrupt the seed
        let app = app_identity_path_in(home.path());
        let seed = fs::read(&app).unwrap();
        fs::write(&app, [&seed[..], &[0u8; 4]].concat()).unwrap();
        write_ssh_key(home.path(), &make_ed25519_key());

        let err = load_with_home(home.path()).unwrap_err();
        assert!(
            err.contains("invalid length"),
            "corrupt app identity must fail loudly instead of switching keys, got: {err}"
        );
    }

    #[test]
    fn mints_when_no_ssh_key() {
        let home = TempDir::new().unwrap();
        let minted = load_with_home(home.path()).unwrap();
        assert!(crate::ssh_keys::ed25519_pubkey_raw(&minted).is_some());
        assert!(app_identity_path_in(home.path()).exists());
    }

    #[test]
    fn unparseable_ssh_key_is_not_adopted() {
        // Covers passphrase-protected default keys too: without the ssh-key
        // crate's `encryption` feature they parse to `Err`, the same skip
        // path as any other unparseable file. Adoption must fall through to
        // minting, never fail the start.
        let home = TempDir::new().unwrap();
        let ssh_dir = home.path().join(".ssh");
        fs::create_dir_all(&ssh_dir).unwrap();
        fs::write(ssh_dir.join("id_ed25519"), b"not an openssh key at all").unwrap();

        let minted = load_with_home(home.path()).unwrap();
        assert!(crate::ssh_keys::ed25519_pubkey_raw(&minted).is_some());
        assert!(app_identity_path_in(home.path()).exists());
    }

    #[test]
    fn override_still_wins() {
        let home = TempDir::new().unwrap();
        write_ssh_key(home.path(), &make_ed25519_key());
        let override_dir = TempDir::new().unwrap();
        let override_key = make_ed25519_key();
        override_key
            .write_openssh_file(&override_dir.path().join("custom"), LineEnding::LF)
            .unwrap();

        let loaded = temp_env::with_var("HOME", Some(home.path()), || {
            load_or_init_runtime_identity(Some(&override_dir.path().join("custom")))
        })
        .unwrap();
        assert_eq!(
            crate::ssh_keys::ed25519_pubkey_raw(&loaded),
            crate::ssh_keys::ed25519_pubkey_raw(&override_key)
        );
        assert!(!app_identity_path_in(home.path()).exists());
    }

    /// app_identity_path() under a specific HOME (test-only mirror).
    fn app_identity_path_in(home: &Path) -> PathBuf {
        home.join(".omt").join("identity.ed25519")
    }
}

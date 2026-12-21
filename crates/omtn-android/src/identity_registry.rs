#[path = "../../identity_registry.rs"]
mod registry_core;

pub use registry_core::*;

/// Compare the full public key when binding a container or retiring a PEM.
pub(crate) fn entry_pubkey_raw(entry: &IdentityKeyEntry) -> std::result::Result<Vec<u8>, String> {
    let pubkey = ssh_key::PublicKey::from_openssh(&entry.pubkey_ssh)
        .map_err(|e| format!("key_file_invalid: registered public key unparsable: {e}"))?;
    use ssh_key::public::{EcdsaPublicKey, KeyData};
    match pubkey.key_data() {
        KeyData::Ed25519(key) => Ok(key.0.to_vec()),
        KeyData::Ecdsa(EcdsaPublicKey::NistP384(key)) => Ok(key.as_bytes().to_vec()),
        _ => Err("key_file_invalid: unsupported terminal identity key".into()),
    }
}

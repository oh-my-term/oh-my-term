//! OPAQUE PAKE, browser client (gitea#25) — the wasm half of the pair.
//!
//! This crate is the `omt-pake-wasm` companion of
//! `omtc-lib/src/pake.rs` (the device/server half): the browser runs the
//! OPAQUE *client* against the device's server role over the relayed
//! TYPE_AUTH exchange (KE1 → KE2 → KE3). The suite constants below are a
//! byte-for-byte MIRROR of the device side — the two files must change
//! together, and the wasm↔native interop test is what proves they did not
//! drift (a mock does not count).
//!
//! Why a wasm build at all: no maintained JS implementation of RFC 9807
//! interops with opaque-ke's encoding, and "same crate, same version" is
//! the only serialization guarantee we can actually pin. The vendor script
//! (release/scripts/rebuild-pake-vendor.sh) inlines the built wasm as
//! base64 into a single self-contained JS file under
//! `omta web/src/js/vendor/` — same pattern as the vendored argon2id.

use argon2::{Algorithm, Argon2, Params, Version};
use opaque_ke::{CipherSuite, CredentialResponse, Identifiers};
use rand_core::OsRng;
use wasm_bindgen::prelude::*;

// ── suite (MIRROR of omtc-lib/src/pake.rs — keep in lockstep) ────────────

pub struct OmtPake;

impl CipherSuite for OmtPake {
    type OprfCs = opaque_ke::Ristretto255;
    type KeyExchange = opaque_ke::TripleDh<opaque_ke::Ristretto255, sha2::Sha512>;
    type Ksf = Argon2<'static>;
}

/// Same OWASP profile as the retired omt-passwd-k1 domain (m=19456 KiB,
/// t=2, p=1) — mirror of `omtc_lib::pake::ksf()`.
pub fn ksf() -> Argon2<'static> {
    let params = Params::new(19456, 2, 1, None).expect("static argon2 params are valid");
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
}

/// Mirror of `omtc_lib::pake::CREDENTIAL_ID`.
pub const CREDENTIAL_ID: &[u8] = b"omt-device-passwd";

/// Mirror of `omtc_lib::pake::identifiers`: server_id = the device's
/// identity public key (delivered to the browser on the KE2 frame).
fn identifiers(device_identity_pubkey_raw: &[u8]) -> Identifiers<'_> {
    Identifiers {
        client: None,
        server: Some(device_identity_pubkey_raw),
    }
}

// ── exported client steps ────────────────────────────────────────────────

/// Start a login: returns `[ke1, state]` as two Uint8Arrays. `state` is
/// opaque client state (opaque-ke's serialized ClientLogin) the caller
/// holds in memory for the round-trip and feeds back to
/// [`client_login_finish`]. Never persist it — it is single-use and
/// short-lived by construction (the server's pending slot expires in 60s).
#[wasm_bindgen]
pub fn client_login_start(password: &str) -> Result<Vec<u8>, JsError> {
    let start = opaque_ke::ClientLogin::<OmtPake>::start(&mut OsRng, password.as_bytes())
        .map_err(|e| JsError::new(&format!("client login start: {e:?}")))?;
    // Flattened [u32-be ke1_len || ke1 || state] — one allocation, trivial
    // to split in JS; avoids depending on js-sys array semantics.
    let ke1 = start.message.serialize().to_vec();
    let state = start.state.serialize().to_vec();
    let mut out = Vec::with_capacity(4 + ke1.len() + state.len());
    out.extend_from_slice(&(ke1.len() as u32).to_be_bytes());
    out.extend_from_slice(&ke1);
    out.extend_from_slice(&state);
    Ok(out)
}

/// Finish a login: verify KE2 and produce KE3.
///
/// `state_blob` is the flattened output of [`client_login_start`];
/// `context` is the deterministic context BOTH ends build from local
/// handshake state (see `pake.rs::build_context` — the browser mirrors the
/// same encoding); `server_id` is the device identity pubkey carried on
/// the KE2 frame.
#[wasm_bindgen]
pub fn client_login_finish(
    state_blob: &[u8],
    password: &str,
    ke2: &[u8],
    context: &[u8],
    server_id: &[u8],
) -> Result<Vec<u8>, JsError> {
    let (ke1_len_bytes, rest) = state_blob
        .split_at_checked(4)
        .ok_or_else(|| JsError::new("pake client state malformed (missing length prefix)"))?;
    let ke1_len = u32::from_be_bytes(
        ke1_len_bytes
            .try_into()
            .map_err(|_| JsError::new("pake client state malformed"))?,
    ) as usize;
    let (_ke1_bytes, state_bytes) = rest
        .split_at_checked(ke1_len)
        .ok_or_else(|| JsError::new("pake client state malformed (short)"))?;
    let state = opaque_ke::ClientLogin::<OmtPake>::deserialize(state_bytes)
        .map_err(|e| JsError::new(&format!("client state decode: {e:?}")))?;
    let response = CredentialResponse::<OmtPake>::deserialize(ke2)
        .map_err(|e| JsError::new(&format!("ke2 decode: {e:?}")))?;
    let finish = state
        .finish(
            &mut OsRng,
            password.as_bytes(),
            response,
            opaque_ke::ClientLoginFinishParameters {
                context: Some(context),
                identifiers: identifiers(server_id),
                ksf: Some(&ksf()),
            },
        )
        .map_err(|e| JsError::new(&format!("client login finish: {e:?}")))?;
    Ok(finish.message.serialize().to_vec())
}

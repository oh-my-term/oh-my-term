//! Three-step authenticated handshake with a Commit-Reveal SAS (design §3.3).
//!
//! Both ends run the same authenticated key exchange over an authenticated
//! account certificate; the message framing is a length-prefixed byte stream
//! supplied by [`FrameIo`] (direct TCP in production, an in-memory duplex in
//! tests).

use crate::cert::PeerAccountCert;
use crate::domains::{
    constant_time_eq, hkdf_sha256, hmac_sha256, sha256, DOMAIN_HELLO_GATE, DOMAIN_HS,
    DOMAIN_HS_AEAD, DOMAIN_HS_AUTH, DOMAIN_HS_KEY, DOMAIN_SAS, DOMAIN_SAS_COMMIT,
    DOMAIN_TRANSPORT,
};
use crate::identity::PeerIdentity;
use crate::session::SessionCrypto;
use crate::wire::{HelloReplyPrefix, PeerHello, HELLO_REPLY_PREFIX_LEN, MAX_HANDSHAKE_CT_LEN};
use crate::{PeerError, Result};
use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{ChaCha20Poly1305, KeyInit, Nonce};
use zeroize::Zeroizing;

const TAG_LEN: usize = 16;
const ZERO_NONCE: [u8; 12] = [0u8; 12];

pub trait FrameIo {
    fn write_message(&mut self, bytes: &[u8]) -> Result<()>;
    fn read_message(&mut self, max: usize) -> Result<Vec<u8>>;
}

#[derive(Clone)]
pub struct LocalAuth {
    pub identity: PeerIdentity,
    pub cert: PeerAccountCert,
    pub name: String,
    pub os: String,
}

#[derive(Clone)]
pub struct TrustConfig {
    pub local_only: bool,
    pub trusted_keys: Vec<([u8; 8], [u8; 32])>,
    pub server_id: [u8; 16],
    pub user_id: String,
    pub min_auth_ver: u64,
    pub now_unix: i64,
}

// Reserved for SAS-paired devices on the local network. Local credentials
// have their own identity and never satisfy verification under omts keys.
pub const LOCAL_SERVER_ID: [u8; 16] = *b"OMT-LOCAL-PEERS!";
pub const LOCAL_USER_ID: &str = "local-network";
const LOCAL_CERT_KID: [u8; 8] = *b"omt-lan1";

pub fn local_certificate(identity: &PeerIdentity, now: i64) -> Result<PeerAccountCert> {
    let mut cert = PeerAccountCert {
        kid: LOCAL_CERT_KID, server_id: LOCAL_SERVER_ID, user_id: LOCAL_USER_ID.into(),
        peer_pubkey: identity.public_key(), auth_ver: 1, issued_at: now,
        expires_at: now.saturating_add(crate::cert::CERT_MAX_TTL_SECS),
        signature: [0; 64],
    };
    cert.signature = identity.sign(&cert.payload()?);
    Ok(cert)
}

pub fn local_public_gate() -> [u8; 32] {
    sha256(&[b"omt-peer-local-discovery-v1"])
}

pub fn local_key_gate(pubkey: &[u8; 32]) -> [u8; 32] {
    sha256(&[b"omt-peer-local-known-identity-v1", pubkey])
}

pub struct Established {
    pub crypto: SessionCrypto,
    pub remote_pubkey: [u8; 32],
    pub remote_cert: PeerAccountCert,
    /// Our own certificate as presented in this handshake. The session may
    /// not outlive either side's authorization, so the engine takes the
    /// earlier of the two expiry times.
    pub local_cert: PeerAccountCert,
    pub remote_name: String,
    pub remote_os: String,
    pub sas: u32,
    pub h_final: [u8; 32],
}

fn random32() -> Result<[u8; 32]> {
    let mut out = [0u8; 32];
    getrandom::fill(&mut out).map_err(|e| PeerError::Other(format!("entropy: {e}")))?;
    Ok(out)
}

fn put_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn put_str16(out: &mut Vec<u8>, value: &str) -> Result<()> {
    let bytes = value.as_bytes();
    let len = u16::try_from(bytes.len()).map_err(|_| PeerError::Protocol("string too long"))?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}

fn take_str16(data: &[u8], cursor: &mut usize) -> Result<String> {
    if *cursor + 2 > data.len() {
        return Err(PeerError::Protocol("auth body string length missing"));
    }
    let len = u16::from_be_bytes([data[*cursor], data[*cursor + 1]]) as usize;
    *cursor += 2;
    let end = cursor
        .checked_add(len)
        .ok_or(PeerError::Protocol("auth body string overflow"))?;
    if end > data.len() {
        return Err(PeerError::Protocol("auth body string truncated"));
    }
    let value = std::str::from_utf8(&data[*cursor..end])
        .map_err(|_| PeerError::Protocol("auth body string is not UTF-8"))?
        .to_string();
    *cursor = end;
    Ok(value)
}

/// Authenticated body carried in `ct_R` / `ct_I`.
///
/// Layout: `[pubkey 32][cert_len u16][cert][name str16][os str16][r_i 32?][sig 64]`.
/// `r_i` is present only in the initiator's body.
struct AuthBody {
    pubkey: [u8; 32],
    cert: Vec<u8>,
    name: String,
    os: String,
    r_i: Option<[u8; 32]>,
    sig: [u8; 64],
}

impl AuthBody {
    fn encode(&self) -> Result<Vec<u8>> {
        if self.cert.is_empty() || self.cert.len() > MAX_HANDSHAKE_CT_LEN {
            return Err(PeerError::Protocol("auth body certificate length out of range"));
        }
        if self.name.len() > 128 || self.os.len() > 64 {
            return Err(PeerError::Protocol("auth body display strings are too long"));
        }
        let mut out = Vec::with_capacity(64 + self.cert.len());
        out.extend_from_slice(&self.pubkey);
        put_u16(&mut out, self.cert.len() as u16);
        out.extend_from_slice(&self.cert);
        put_str16(&mut out, &self.name)?;
        put_str16(&mut out, &self.os)?;
        if let Some(r_i) = self.r_i {
            out.extend_from_slice(&r_i);
        }
        out.extend_from_slice(&self.sig);
        Ok(out)
    }

    fn decode(data: &[u8], expect_r_i: bool) -> Result<Self> {
        let minimum = 32 + 2 + 2 + 2 + 64;
        if data.len() < minimum {
            return Err(PeerError::Protocol("auth body is truncated"));
        }
        let pubkey: [u8; 32] = data[..32].try_into().unwrap();
        let cert_len = u16::from_be_bytes([data[32], data[33]]) as usize;
        let mut cursor: usize = 34;
        let cert_end = cursor
            .checked_add(cert_len)
            .ok_or(PeerError::Protocol("auth body certificate overflow"))?;
        if cert_end > data.len() {
            return Err(PeerError::Protocol("auth body certificate truncated"));
        }
        let cert = data[cursor..cert_end].to_vec();
        cursor = cert_end;
        let name = take_str16(data, &mut cursor)?;
        let os = take_str16(data, &mut cursor)?;
        if name.len() > 128 || os.len() > 64 {
            return Err(PeerError::Protocol("auth body display strings are too long"));
        }
        let r_i = if expect_r_i {
            if cursor + 32 + 64 != data.len() {
                return Err(PeerError::Protocol("auth body initiator suffix is malformed"));
            }
            let value: [u8; 32] = data[cursor..cursor + 32].try_into().unwrap();
            cursor += 32;
            Some(value)
        } else {
            if cursor + 64 != data.len() {
                return Err(PeerError::Protocol("auth body responder suffix is malformed"));
            }
            None
        };
        let sig: [u8; 64] = data[cursor..cursor + 64].try_into().unwrap();
        Ok(Self {
            pubkey,
            cert,
            name,
            os,
            r_i,
            sig,
        })
    }
}

fn hs_keys(dh_ee: &[u8], h0: &[u8; 32]) -> (Zeroizing<Vec<u8>>, Zeroizing<Vec<u8>>) {
    (
        Zeroizing::new(hkdf_sha256(dh_ee, DOMAIN_HS_KEY, &[h0, b"i2r"], 32)),
        Zeroizing::new(hkdf_sha256(dh_ee, DOMAIN_HS_KEY, &[h0, b"r2i"], 32)),
    )
}

fn hs_seal(key: &[u8], direction: u8, digest: &[u8; 32], plaintext: &[u8]) -> Result<Vec<u8>> {
    let cipher = ChaCha20Poly1305::new_from_slice(key)
        .map_err(|_| PeerError::Auth("handshake key length is invalid"))?;
    let mut aad = Vec::with_capacity(DOMAIN_HS_AEAD.len() + 1 + 32);
    aad.extend_from_slice(DOMAIN_HS_AEAD);
    aad.push(direction);
    aad.extend_from_slice(digest);
    cipher
        .encrypt(
            Nonce::from_slice(&ZERO_NONCE),
            Payload {
                msg: plaintext,
                aad: &aad,
            },
        )
        .map_err(|_| PeerError::Auth("handshake encryption failed"))
}

fn hs_open(key: &[u8], direction: u8, digest: &[u8; 32], ciphertext: &[u8]) -> Result<Vec<u8>> {
    let cipher = ChaCha20Poly1305::new_from_slice(key)
        .map_err(|_| PeerError::Auth("handshake key length is invalid"))?;
    let mut aad = Vec::with_capacity(DOMAIN_HS_AEAD.len() + 1 + 32);
    aad.extend_from_slice(DOMAIN_HS_AEAD);
    aad.push(direction);
    aad.extend_from_slice(digest);
    cipher
        .decrypt(
            Nonce::from_slice(&ZERO_NONCE),
            Payload {
                msg: ciphertext,
                aad: &aad,
            },
        )
        .map_err(|_| PeerError::Auth("handshake authentication failed"))
}

fn auth_signature_input(
    direction: u8,
    digest: &[u8; 32],
    pubkey: &[u8; 32],
    cert: &[u8],
    r_i: Option<&[u8; 32]>,
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(DOMAIN_HS_AUTH);
    out.push(direction);
    out.extend_from_slice(digest);
    out.extend_from_slice(pubkey);
    out.extend_from_slice(&sha256(&[cert]));
    if let Some(r_i) = r_i {
        out.extend_from_slice(r_i);
    }
    out
}

fn verify_peer_cert(
    trust: &TrustConfig,
    local: &LocalAuth,
    body: &AuthBody,
) -> Result<PeerAccountCert> {
    let cert = PeerAccountCert::decode(&body.cert)?;
    let local_keys = [(LOCAL_CERT_KID, body.pubkey)];
    let trusted_keys = if trust.local_only && trust.trusted_keys.is_empty()
        && trust.server_id == LOCAL_SERVER_ID && trust.user_id == LOCAL_USER_ID
        && local.cert.server_id == LOCAL_SERVER_ID && local.cert.kid == LOCAL_CERT_KID
    {
        local_keys.as_slice()
    } else {
        trust.trusted_keys.as_slice()
    };
    cert.validate_for_handshake(
        trusted_keys,
        &trust.server_id,
        &trust.user_id,
        &local.identity.public_key(),
        &body.pubkey,
        trust.min_auth_ver,
        trust.now_unix,
    )?;
    Ok(cert)
}

fn verify_signature(
    pubkey: &[u8; 32],
    input: &[u8],
    signature: &[u8; 64],
) -> Result<()> {
    use ed25519_dalek::{Signature, VerifyingKey};
    let key = VerifyingKey::from_bytes(pubkey)
        .map_err(|_| PeerError::Auth("peer public key is malformed"))?;
    key.verify_strict(input, &Signature::from_bytes(signature))
        .map_err(|_| PeerError::Auth("peer handshake signature mismatch"))
}

fn sas_code(dh_ee: &[u8], h_final: &[u8; 32], r_i: &[u8; 32], r_r: &[u8; 32]) -> u32 {
    let raw = hkdf_sha256(dh_ee, DOMAIN_SAS, &[h_final, r_i, r_r], 8);
    u32::from_be_bytes(raw[..4].try_into().unwrap()) % 1_000_000
}

fn derive_transport(
    dh_ee: &[u8],
    h_final: &[u8; 32],
) -> (Zeroizing<[u8; 32]>, Zeroizing<[u8; 32]>) {
    let i2r: [u8; 32] = hkdf_sha256(dh_ee, DOMAIN_TRANSPORT, &[h_final, b"i2r"], 32)
        .try_into()
        .unwrap();
    let r2i: [u8; 32] = hkdf_sha256(dh_ee, DOMAIN_TRANSPORT, &[h_final, b"r2i"], 32)
        .try_into()
        .unwrap();
    (Zeroizing::new(i2r), Zeroizing::new(r2i))
}

fn hello_gate_proof(k_lan_disc: &[u8], hello: &PeerHello) -> [u8; 16] {
    let mac = hmac_sha256(
        k_lan_disc,
        &[
            DOMAIN_HELLO_GATE,
            &hello.eph_pub,
            &hello.nonce,
            &hello.commit,
        ],
    );
    let mut out = [0u8; 16];
    out.copy_from_slice(&mac[..16]);
    out
}

/// Initiator side. `expected_peer_pubkey` pins a paired peer's key.
pub fn initiate(
    io: &mut impl FrameIo,
    local: &LocalAuth,
    trust: &TrustConfig,
    lan_disc_keys: &[[u8; 32]],
    expected_peer_pubkey: Option<&[u8; 32]>,
) -> Result<Established> {
    use x25519_dalek::{EphemeralSecret, PublicKey};
    let eph_secret = EphemeralSecret::random();
    let eph_pub = PublicKey::from(&eph_secret).to_bytes();
    let nonce_i = random32()?;
    let r_i = Zeroizing::new(random32()?);
    let commit_i = sha256(&[DOMAIN_SAS_COMMIT, &eph_pub, &nonce_i, &*r_i]);
    let gate_key = lan_disc_keys
        .first()
        .ok_or_else(|| PeerError::Other("no LAN discovery key".into()))?;
    let hello = PeerHello {
        eph_pub,
        nonce: nonce_i,
        commit: commit_i,
        acct_proof: hello_gate_proof(gate_key, &PeerHello {
            eph_pub,
            nonce: nonce_i,
            commit: commit_i,
            acct_proof: [0u8; 16],
        }),
    };
    let hello_bytes = hello.encode();
    io.write_message(&hello_bytes)?;

    let reply = io.read_message(HELLO_REPLY_PREFIX_LEN + 4 + MAX_HANDSHAKE_CT_LEN)?;
    if reply.len() < HELLO_REPLY_PREFIX_LEN + 4 + TAG_LEN {
        return Err(PeerError::Protocol("hello reply is truncated"));
    }
    let prefix = HelloReplyPrefix::decode(&reply[..HELLO_REPLY_PREFIX_LEN])?;
    let ct_len_r = u32::from_be_bytes(
        reply[HELLO_REPLY_PREFIX_LEN..HELLO_REPLY_PREFIX_LEN + 4]
            .try_into()
            .unwrap(),
    ) as usize;
    if !(TAG_LEN + 1..=MAX_HANDSHAKE_CT_LEN).contains(&ct_len_r) {
        return Err(PeerError::Protocol("hello reply ciphertext length out of range"));
    }
    let ct_r = &reply[HELLO_REPLY_PREFIX_LEN + 4..];
    if ct_r.len() != ct_len_r {
        return Err(PeerError::Protocol("hello reply ciphertext length mismatch"));
    }
    let peer_public = PublicKey::from(prefix.eph_pub);
    let dh = eph_secret.diffie_hellman(&peer_public);
    if dh.as_bytes() == &[0u8; 32] {
        return Err(PeerError::Auth("DH shared secret is all zero"));
    }
    let dh_ee = Zeroizing::new(*dh.as_bytes());
    let h0 = sha256(&[DOMAIN_HS, &hello_bytes, &reply[..HELLO_REPLY_PREFIX_LEN]]);
    let (k_i2r, k_r2i) = hs_keys(dh_ee.as_ref(), &h0);
    let plaintext_r = hs_open(&k_r2i, b'R', &h0, ct_r)?;
    let body_r = AuthBody::decode(&plaintext_r, false)?;
    let cert_r = verify_peer_cert(trust, local, &body_r)?;
    let sign_input_r = auth_signature_input(b'R', &h0, &body_r.pubkey, &body_r.cert, None);
    verify_signature(&body_r.pubkey, &sign_input_r, &body_r.sig)?;
    if let Some(expected) = expected_peer_pubkey {
        if expected != &body_r.pubkey {
            return Err(PeerError::KeyMismatch);
        }
    }

    let h1 = sha256(&[
        DOMAIN_HS,
        &h0,
        &(ct_len_r as u32).to_be_bytes(),
        ct_r,
    ]);
    let cert_i_bytes = local.cert.encode()?;
    let sign_input_i = auth_signature_input(
        b'I',
        &h1,
        &local.identity.public_key(),
        &cert_i_bytes,
        Some(&r_i),
    );
    let body_i = AuthBody {
        pubkey: local.identity.public_key(),
        cert: cert_i_bytes,
        name: local.name.clone(),
        os: local.os.clone(),
        r_i: Some(*r_i),
        sig: local.identity.sign(&sign_input_i),
    };
    let plaintext_i = body_i.encode()?;
    let ct_i = hs_seal(&k_i2r, b'I', &h1, &plaintext_i)?;
    let mut msg3 = Vec::with_capacity(7 + ct_i.len());
    msg3.extend_from_slice(&crate::PROTOCOL.to_be_bytes());
    msg3.push(crate::wire::MSG_AUTH_FINISH);
    msg3.extend_from_slice(&(ct_i.len() as u32).to_be_bytes());
    msg3.extend_from_slice(&ct_i);
    io.write_message(&msg3)?;

    let h_final = sha256(&[
        DOMAIN_HS,
        &h1,
        &(ct_i.len() as u32).to_be_bytes(),
        &ct_i,
    ]);
    let (k_i2r, k_r2i) = derive_transport(dh_ee.as_ref(), &h_final);
    let sas = sas_code(dh_ee.as_ref(), &h_final, &r_i, &prefix.r_r);
    Ok(Established {
        crypto: SessionCrypto::new(&k_i2r, &k_r2i, true),
        remote_pubkey: body_r.pubkey,
        remote_cert: cert_r,
        local_cert: local.cert.clone(),
        remote_name: body_r.name,
        remote_os: body_r.os,
        sas,
        h_final,
    })
}

/// Responder side. An invalid account gate returns an error WITHOUT writing
/// any reply: the caller must close the socket (design §4.1).
pub fn respond(
    io: &mut impl FrameIo,
    local: &LocalAuth,
    trust: &TrustConfig,
    lan_disc_keys: &[[u8; 32]],
) -> Result<Established> {
    use x25519_dalek::{EphemeralSecret, PublicKey};
    let hello_bytes = io.read_message(crate::wire::HELLO_LEN)?;
    let hello = PeerHello::decode(&hello_bytes)?;
    let gate_ok = lan_disc_keys
        .iter()
        .any(|key| constant_time_eq(&hello_gate_proof(key, &hello), &hello.acct_proof));
    if !gate_ok {
        return Err(PeerError::Auth("LAN account gate failed"));
    }

    let eph_secret = EphemeralSecret::random();
    let eph_pub = PublicKey::from(&eph_secret).to_bytes();
    let nonce_r = random32()?;
    let r_r = Zeroizing::new(random32()?);
    let prefix = HelloReplyPrefix {
        eph_pub,
        nonce: nonce_r,
        r_r: *r_r,
    };
    let prefix_bytes = prefix.encode();
    let peer_public = PublicKey::from(hello.eph_pub);
    let dh = eph_secret.diffie_hellman(&peer_public);
    if dh.as_bytes() == &[0u8; 32] {
        return Err(PeerError::Auth("DH shared secret is all zero"));
    }
    let dh_ee = Zeroizing::new(*dh.as_bytes());
    let h0 = sha256(&[DOMAIN_HS, &hello_bytes, &prefix_bytes]);
    let (k_i2r, k_r2i) = hs_keys(dh_ee.as_ref(), &h0);

    let cert_r_bytes = local.cert.encode()?;
    let sign_input_r = auth_signature_input(
        b'R',
        &h0,
        &local.identity.public_key(),
        &cert_r_bytes,
        None,
    );
    let body_r = AuthBody {
        pubkey: local.identity.public_key(),
        cert: cert_r_bytes,
        name: local.name.clone(),
        os: local.os.clone(),
        r_i: None,
        sig: local.identity.sign(&sign_input_r),
    };
    let ct_r = hs_seal(&k_r2i, b'R', &h0, &body_r.encode()?)?;
    let mut msg2 = Vec::with_capacity(prefix_bytes.len() + 4 + ct_r.len());
    msg2.extend_from_slice(&prefix_bytes);
    msg2.extend_from_slice(&(ct_r.len() as u32).to_be_bytes());
    msg2.extend_from_slice(&ct_r);
    io.write_message(&msg2)?;

    let msg3 = io.read_message(7 + MAX_HANDSHAKE_CT_LEN)?;
    if msg3.len() < 7 + TAG_LEN + 1 {
        return Err(PeerError::Protocol("auth finish is truncated"));
    }
    let version = u16::from_be_bytes([msg3[0], msg3[1]]);
    if version != crate::PROTOCOL {
        return Err(PeerError::VersionIncompatible {
            peer: version,
            local: crate::PROTOCOL,
        });
    }
    if msg3[2] != crate::wire::MSG_AUTH_FINISH {
        return Err(PeerError::Protocol("auth finish message type mismatch"));
    }
    let ct_len_i = u32::from_be_bytes(msg3[3..7].try_into().unwrap()) as usize;
    if !(TAG_LEN + 1..=MAX_HANDSHAKE_CT_LEN).contains(&ct_len_i) || msg3.len() != 7 + ct_len_i {
        return Err(PeerError::Protocol("auth finish ciphertext length is invalid"));
    }
    let ct_i = &msg3[7..];
    let h1 = sha256(&[DOMAIN_HS, &h0, &(ct_r.len() as u32).to_be_bytes(), &ct_r]);
    let plaintext_i = hs_open(&k_i2r, b'I', &h1, ct_i)?;
    let body_i = AuthBody::decode(&plaintext_i, true)?;
    let r_i = body_i
        .r_i
        .ok_or(PeerError::Protocol("initiator did not reveal r_i"))?;
    let commit = sha256(&[DOMAIN_SAS_COMMIT, &hello.eph_pub, &hello.nonce, &r_i]);
    if !constant_time_eq(&commit, &hello.commit) {
        return Err(PeerError::Auth("SAS commitment mismatch"));
    }
    let cert_i = verify_peer_cert(trust, local, &body_i)?;
    let sign_input_i =
        auth_signature_input(b'I', &h1, &body_i.pubkey, &body_i.cert, Some(&r_i));
    verify_signature(&body_i.pubkey, &sign_input_i, &body_i.sig)?;

    let h_final = sha256(&[
        DOMAIN_HS,
        &h1,
        &(ct_i.len() as u32).to_be_bytes(),
        ct_i,
    ]);
    let (k_i2r, k_r2i) = derive_transport(dh_ee.as_ref(), &h_final);
    let sas = sas_code(dh_ee.as_ref(), &h_final, &r_i, &r_r);
    Ok(Established {
        crypto: SessionCrypto::new(&k_i2r, &k_r2i, false),
        remote_pubkey: body_i.pubkey,
        remote_cert: cert_i,
        local_cert: local.cert.clone(),
        remote_name: body_i.name,
        remote_os: body_i.os,
        sas,
        h_final,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cert::sign_cert;
    use crate::identity::{fingerprint_for, peer_id_for};
    use crate::wire::{ControlFrame, PairStatus};
    use ed25519_dalek::SigningKey;
    use std::sync::mpsc;

    /// Blocking in-memory duplex over two mpsc channels.
    struct Duplex {
        tx: mpsc::Sender<Vec<u8>>,
        rx: mpsc::Receiver<Vec<u8>>,
    }

    impl Duplex {
        fn pair() -> (Self, Self) {
            let (a_tx, b_rx) = mpsc::channel();
            let (b_tx, a_rx) = mpsc::channel();
            (
                Self { tx: a_tx, rx: a_rx },
                Self { tx: b_tx, rx: b_rx },
            )
        }
    }

    impl FrameIo for Duplex {
        fn write_message(&mut self, bytes: &[u8]) -> Result<()> {
            self.tx
                .send(bytes.to_vec())
                .map_err(|_| PeerError::Protocol("peer closed the pipe"))
        }
        fn read_message(&mut self, max: usize) -> Result<Vec<u8>> {
            let frame = self
                .rx
                .recv()
                .map_err(|_| PeerError::Protocol("peer closed the pipe"))?;
            if frame.len() > max {
                return Err(PeerError::Protocol("message exceeds the limit"));
            }
            Ok(frame)
        }
    }

    const NOW: i64 = 1_700_000_000;

    fn fixture_parts(seed: u8, user: &str) -> (LocalAuth, TrustConfig) {
        let deployment = SigningKey::from_bytes(&[9u8; 32]);
        let kid = [3u8; 8];
        let server_id = [7u8; 16];
        let identity = PeerIdentity::from_seed([seed; 32]);
        let cert = sign_cert(
            &deployment,
            kid,
            server_id,
            user,
            identity.public_key(),
            5,
            NOW - 10,
            NOW + 3_600,
        )
        .unwrap();
        let local = LocalAuth {
            identity,
            cert,
            name: format!("device-{seed}"),
            os: "linux".into(),
        };
        let trust = TrustConfig {
            local_only: false,
            trusted_keys: vec![(kid, deployment.verifying_key().to_bytes())],
            server_id,
            user_id: user.to_string(),
            min_auth_ver: 5,
            now_unix: NOW,
        };
        (local, trust)
    }

    #[test]
    fn local_peers_use_signed_identities_and_the_same_pairing_code() {
        let local = |seed| {
            let identity = PeerIdentity::from_seed([seed; 32]);
            LocalAuth {
                cert: local_certificate(&identity, 1_000).unwrap(),
                identity, name: "Nearby".into(), os: "test".into(),
            }
        };
        let trust = TrustConfig {
            local_only: true, trusted_keys: vec![], server_id: LOCAL_SERVER_ID,
            user_id: LOCAL_USER_ID.into(), min_auth_ver: 1, now_unix: 1_000,
        };
        let (mut a, mut b) = Duplex::pair();
        let device_a = local(1);
        let device_b = local(2);
        let key_b = device_b.identity.public_key();
        let gate = local_key_gate(&key_b);
        let server = std::thread::scope(|scope| {
            let server = scope.spawn(|| respond(&mut b, &device_b, &trust, &[gate]).unwrap());
            let client = initiate(&mut a, &device_a, &trust, &[gate], Some(&key_b)).unwrap();
            let server = server.join().unwrap();
            assert_eq!(client.remote_pubkey, key_b);
            assert_eq!(server.remote_pubkey, device_a.identity.public_key());
            assert_eq!(client.sas, server.sas);
            assert_eq!(client.h_final, server.h_final);
            server
        });
        let account_trust = TrustConfig { local_only: false, ..trust };
        let malicious_body = AuthBody {
            pubkey: server.remote_pubkey, cert: server.remote_cert.encode().unwrap(),
            name: String::new(), os: String::new(), r_i: None, sig: [0; 64],
        };
        assert!(verify_peer_cert(&account_trust, &device_b, &malicious_body).is_err());
    }

    fn trust_for(user: &str) -> TrustConfig {
        TrustConfig {
            local_only: false,
            trusted_keys: vec![(
                [3u8; 8],
                SigningKey::from_bytes(&[9u8; 32])
                    .verifying_key()
                    .to_bytes(),
            )],
            server_id: [7u8; 16],
            user_id: user.to_string(),
            min_auth_ver: 5,
            now_unix: NOW,
        }
    }

    fn hex_bytes(value: &str) -> Vec<u8> {
        hex::decode(value).unwrap()
    }

    /// §3.4.4 frozen v1 vectors: every derivation below must match the
    /// independent reference implementation byte for byte.
    #[test]
    fn frozen_v1_handshake_vectors() {
        let deploy = SigningKey::from_bytes(&[9u8; 32]);
        let kid = [3u8; 8];
        let server_id = [7u8; 16];
        let pk_i = PeerIdentity::from_seed([1u8; 32]).public_key();
        let pk_r = PeerIdentity::from_seed([2u8; 32]).public_key();
        assert_eq!(hex::encode(pk_i), "8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c");
        assert_eq!(hex::encode(pk_r), "8139770ea87d175f56a35466c34c7ecccb8d8a91b4ee37a25df60f5b8fc9b394");
        assert_eq!(peer_id_for(&pk_i), "WqNHtkSWg6sOZ5NJGzPV8A");
        assert_eq!(peer_id_for(&pk_r), "RZBEjthtvUTjyhrr4D-71w");
        assert_eq!(
            hex::encode(fingerprint_for(&pk_i)),
            "04617a83e1aebe599a35294e3b8c2d7d07cdc5b1393d8f9b252893ffb87efa64"
        );

        let cert_r = sign_cert(&deploy, kid, server_id, "user-1", pk_r, 5, 1_699_999_990, 1_700_003_600).unwrap();
        assert_eq!(
            hex::encode(cert_r.encode().unwrap()),
            "030303030303030300696f6d742d706565722d6163636f756e742d636572742d763100070707070707070707070707070707070006757365722d318139770ea87d175f56a35466c34c7ecccb8d8a91b4ee37a25df60f5b8fc9b3940000000000000005000000006553f0f6000000006553ff1076c0cad515ff77d30bdb38a1a656fee9daf814954366726e41a1ab1c40f8ed6583f827f08d90bf21b982c945a5715d89179e3cf37a6486a1d5d8157540753809"
        );

        // X25519 static vectors.
        let eph_a = x25519_dalek::StaticSecret::from([0x11u8; 32]);
        let eph_b = x25519_dalek::StaticSecret::from([0x21u8; 32]);
        let eph_pub_i = x25519_dalek::PublicKey::from(&eph_a).to_bytes();
        let eph_pub_r = x25519_dalek::PublicKey::from(&eph_b).to_bytes();
        assert_eq!(hex::encode(eph_pub_i), "7b4e909bbe7ffe44c465a220037d608ee35897d31ef972f07f74892cb0f73f13");
        assert_eq!(hex::encode(eph_pub_r), "7d34a4815fa6b982535e60af3bd9b49556816080f1641ff81d2b7c8ae8268a44");
        let dh = eph_a.diffie_hellman(&x25519_dalek::PublicKey::from(eph_pub_r));
        assert_eq!(hex::encode(dh.as_bytes()), "1a76ab8e3e765cb1e800703bf76838cce95a102532226a7bf512e724a3a85b4a");

        let nonce_i = [0x12u8; 32];
        let r_i = [0x13u8; 32];
        let r_r = [0x23u8; 32];
        let commit_i = sha256(&[DOMAIN_SAS_COMMIT, &eph_pub_i, &nonce_i, &r_i]);
        assert_eq!(hex::encode(commit_i), "0294d0bf98f4a2daaf187ca499a15f7ce62abf8c2b09769faafc9ede3cfa144d");

        let hello = PeerHello {
            eph_pub: eph_pub_i,
            nonce: nonce_i,
            commit: commit_i,
            acct_proof: hello_gate_proof(&[0x2au8; 32], &PeerHello {
                eph_pub: eph_pub_i,
                nonce: nonce_i,
                commit: commit_i,
                acct_proof: [0u8; 16],
            }),
        };
        let msg1 = hello.encode();
        assert_eq!(
            hex::encode(&msg1),
            "4f4d5450000101000000007b4e909bbe7ffe44c465a220037d608ee35897d31ef972f07f74892cb0f73f1312121212121212121212121212121212121212121212121212121212121212120294d0bf98f4a2daaf187ca499a15f7ce62abf8c2b09769faafc9ede3cfa144d7b88017b7eb79f6824ca1d51c7e579ef"
        );
        assert_eq!(hex::encode(hello.acct_proof), "7b88017b7eb79f6824ca1d51c7e579ef");

        let prefix = HelloReplyPrefix {
            eph_pub: eph_pub_r,
            nonce: [0x22u8; 32],
            r_r,
        };
        let prefix_bytes = prefix.encode();
        assert_eq!(
            hex::encode(&prefix_bytes),
            "000102000000007d34a4815fa6b982535e60af3bd9b49556816080f1641ff81d2b7c8ae8268a4422222222222222222222222222222222222222222222222222222222222222222323232323232323232323232323232323232323232323232323232323232323"
        );
        let h0 = sha256(&[DOMAIN_HS, &msg1, &prefix_bytes]);
        assert_eq!(hex::encode(h0), "29577c16ce08fe93b341bd5b55230d7648fb2c8bbf7054ca9bc830ad40885217");

        let (k_i2r, k_r2i) = hs_keys(dh.as_bytes(), &h0);
        assert_eq!(hex::encode(&*k_i2r), "350b7fac0e0e7aafd15eabdda19159f9f0aa415fd871081217d50046e251b44e");
        assert_eq!(hex::encode(&*k_r2i), "c8453a848fad00045d283fd4716d5a1651dc43a3b517f3bdf22ca10a578c9d83");

        let h_final = hex_bytes("554d9e306f757b0b6f174276234dd3179caf458b313522d0c767fd127df9346b");
        let h_final: [u8; 32] = h_final.try_into().unwrap();
        let (t_i2r, t_r2i) = derive_transport(dh.as_bytes(), &h_final);
        assert_eq!(hex::encode(&t_i2r[..]), "97f64099f4d5bdebad19c85816264bd48ed3de6e0245988d21d4f2d6dce39152");
        assert_eq!(hex::encode(&t_r2i[..]), "e2150a75a01b89f6d677039674bc7968bb86642360ed5639a25add60813de0a1");
        assert_eq!(sas_code(dh.as_bytes(), &h_final, &r_i, &r_r), 651_963);

        // First transport frames, seq=0.
        let mut initiator = SessionCrypto::new(&t_i2r, &t_r2i, true);
        let first = initiator.seal(&ControlFrame::PairStatus(PairStatus::Unpaired)).unwrap();
        assert_eq!(
            hex::encode(&first),
            "0001000000000000000000000012a676223b1e950fd51e957b0825f2c9b035ec"
        );
        let mut responder = SessionCrypto::new(&t_i2r, &t_r2i, false);
        let reply = responder.seal(&ControlFrame::PairStatus(PairStatus::Unpaired)).unwrap();
        assert_eq!(
            hex::encode(&reply),
            "0001000000000000000000000012f2667695d6426f7f655ae3517c1db8c0639b"
        );
    }

    #[test]
    fn handshake_establishes_matching_sessions_and_sas() {
        let (a, trust_a) = fixture_parts(1, "user-1");
        let (b, trust_b) = fixture_parts(2, "user-1");
        let key = [42u8; 32];
        let (mut io_a, mut io_b) = Duplex::pair();

        let handle = std::thread::spawn(move || respond(&mut io_b, &b, &trust_b, &[key]));
        let est_a = initiate(&mut io_a, &a, &trust_a, &[key], None).unwrap();
        let est_b = handle.join().unwrap().unwrap();

        assert_eq!(est_a.sas, est_b.sas);
        assert_eq!(est_a.h_final, est_b.h_final);
        assert_eq!(est_a.remote_pubkey, b_pubkey(2));
        assert_eq!(est_b.remote_pubkey, b_pubkey(1));
        assert_eq!(est_a.remote_name, "device-2");
        assert_eq!(est_b.remote_name, "device-1");
    }

    fn b_pubkey(seed: u8) -> [u8; 32] {
        PeerIdentity::from_seed([seed; 32]).public_key()
    }

    #[test]
    fn handshake_rejects_cross_account_certificate() {
        let (a, trust_a) = fixture_parts(1, "user-1");
        let (b, _) = fixture_parts(2, "user-2");
        let key = [1u8; 32];
        let (mut io_a, mut io_b) = Duplex::pair();
        let handle = std::thread::spawn(move || {
            let _ = respond(&mut io_b, &b, &trust_for("user-2"), &[key]);
        });
        assert!(initiate(&mut io_a, &a, &trust_a, &[key], None).is_err());
        // Drop our end so the responder's blocking read fails instead of hanging.
        drop(io_a);
        handle.join().unwrap();
    }

    #[test]
    fn wrong_lan_gate_is_silent_and_rejected() {
        let (a, trust_a) = fixture_parts(1, "user-1");
        let (b, trust_b) = fixture_parts(2, "user-1");
        let (mut io_a, mut io_b) = Duplex::pair();
        let handle = std::thread::spawn(move || respond(&mut io_b, &b, &trust_b, &[[2u8; 32]]));
        let outcome = initiate(&mut io_a, &a, &trust_a, &[[1u8; 32]], None);
        assert!(outcome.is_err());
        drop(io_a);
        assert!(matches!(handle.join().unwrap(), Err(PeerError::Auth(_))));
    }

    #[test]
    fn expected_peer_key_mismatch_is_reported() {
        let (a, trust_a) = fixture_parts(1, "user-1");
        let (b, trust_b) = fixture_parts(2, "user-1");
        let key = [5u8; 32];
        let (mut io_a, mut io_b) = Duplex::pair();
        let handle = std::thread::spawn(move || {
            let _ = respond(&mut io_b, &b, &trust_b, &[key]);
        });
        let result = initiate(&mut io_a, &a, &trust_a, &[key], Some(&[0u8; 32]));
        assert!(matches!(result, Err(PeerError::KeyMismatch)));
        drop(io_a);
        handle.join().unwrap();
    }

    #[test]
    fn second_lan_key_previous_epoch_also_passes_the_gate() {
        let (a, trust_a) = fixture_parts(1, "user-1");
        let (b, trust_b) = fixture_parts(2, "user-1");
        let key = [8u8; 32];
        let old = [9u8; 32];
        let (mut io_a, mut io_b) = Duplex::pair();
        let handle = std::thread::spawn(move || respond(&mut io_b, &b, &trust_b, &[key, old]));
        let est = initiate(&mut io_a, &a, &trust_a, &[key], None).unwrap();
        assert_eq!(est.remote_name, "device-2");
        handle.join().unwrap().unwrap();
    }
}

//! Strict CNSA 2.0 direct handshake: ML-KEM-1024, ML-DSA-87, AES-256-GCM v3.
//!
//! This path is direct-only and fail-closed. It never falls back to X25519, Ed25519 or v2.

use base::{
    config::keys::{OPTION_CNSA_MODE, OPTION_DIRECT_PAIRING_KEY},
    message_proto::*,
};
use bytes::Bytes;
use hbb_common::{
    anyhow::anyhow,
    bail,
    config::{Config, LocalConfig, CONNECT_TIMEOUT, READ_TIMEOUT},
    kem, log,
    protobuf::Message as _,
    rendezvous_proto::IdPk,
    sodiumoxide::crypto::secretbox,
    tcp::KxTranscript,
    timeout,
    ResultType, Stream,
};
use sha2::{Digest, Sha384};
use std::collections::HashMap;

/// Local option holding the JSON map of peer address -> base64 ML-DSA-87 key.
const TRUSTED_PEERS: &str = "direct-trusted-peers";

pub fn cnsa_mode() -> bool {
    Config::get_option(OPTION_CNSA_MODE) == "Y"
}

fn transcript(id_pk: &[u8], kem_ciphertext: &[u8], client_pq_pk: &[u8]) -> [u8; 48] {
    let mut h = Sha384::new();
    h.update(b"rustdesk-cnsa-v3\0");
    for part in [id_pk, kem_ciphertext, client_pq_pk] {
        h.update((part.len() as u32).to_be_bytes());
        h.update(part);
    }
    h.finalize().into()
}

fn zero_key() -> secretbox::Key {
    secretbox::Key([0u8; secretbox::KEYBYTES])
}

fn parse_pins(raw: &str) -> HashMap<String, String> {
    serde_json::from_str(raw).unwrap_or_default()
}

fn require_pairing_key(pairing_key: &str) -> ResultType<()> {
    let trimmed = pairing_key.trim();
    if trimmed.is_empty() {
        bail!("CNSA direct mode requires a pairing key");
    }
    match crate::decode64(trimmed) {
        Ok(bytes) if bytes.len() >= 32 => Ok(()),
        _ => bail!("CNSA direct pairing key must be base64 encoding at least 32 bytes"),
    }
}

/// Check a peer's base64 ML-DSA public key against its pin.
///
/// Returns `Ok(true)` when the peer was newly pinned (the caller must persist the map) and
/// `Ok(false)` when it matched an existing pin. A changed key fails closed.
fn check_pin(
    pins: &mut HashMap<String, String>,
    peer: &str,
    pk_b64: &str,
) -> ResultType<bool> {
    match pins.get(peer) {
        Some(pinned) if pinned != pk_b64 => bail!(
            "CNSA direct peer identity changed; clear {TRUSTED_PEERS} to re-pair"
        ),
        Some(_) => Ok(false),
        None => {
            pins.insert(peer.to_owned(), pk_b64.to_owned());
            Ok(true)
        }
    }
}

async fn read_msg(stream: &mut Stream) -> ResultType<Message> {
    let bytes = timeout(READ_TIMEOUT, stream.next())
        .await?
        .ok_or_else(|| anyhow!("peer closed during CNSA handshake"))??;
    Ok(Message::parse_from_bytes(&bytes)?)
}

pub async fn server_handshake(stream: &mut Stream) -> ResultType<()> {
    let pairing_key = Config::get_option(OPTION_DIRECT_PAIRING_KEY)
        .trim()
        .to_owned();
    server_handshake_with_key(stream, &pairing_key).await
}

pub(crate) async fn server_handshake_with_key(
    stream: &mut Stream,
    pairing_key: &str,
) -> ResultType<()> {
    if pairing_key.trim().is_empty() {
        bail!("CNSA direct mode requires a pairing key");
    }
    require_pairing_key(pairing_key)?;
    let (kem_pk, kem_sk) = kem::generate();
    let (pq_sk, pq_pk) = Config::get_pq_key_pair();
    let id_pk = IdPk {
        id: Config::get_id(),
        kx_version: 3,
        kem_pk: Bytes::from(kem_pk),
        pq_pk: Bytes::from(pq_pk),
        ..Default::default()
    };
    let id_pk_bytes = id_pk.write_to_bytes()?;
    let pq_signature = hbb_common::pq_sig::sign(&pq_sk, &id_pk_bytes)?;
    let mut msg = Message::new();
    msg.set_signed_id(SignedId {
        id_pk: id_pk_bytes.clone().into(),
        pq_signature: pq_signature.into(),
        ..Default::default()
    });
    timeout(CONNECT_TIMEOUT, stream.send(&msg)).await??;

    let msg_in = read_msg(stream).await?;
    let Some(message::Union::PublicKey(pk)) = msg_in.union else {
        bail!("CNSA handshake expected a public key");
    };
    if pk.kx_version != 3
        || pk.kem_ciphertext.is_empty()
        || pk.pq_pk.is_empty()
        || pk.pq_signature.is_empty()
    {
        bail!("CNSA handshake requires v3 ML-KEM and ML-DSA material");
    }
    let transcript = transcript(&id_pk_bytes, pk.kem_ciphertext.as_ref(), pk.pq_pk.as_ref());
    if !hbb_common::pq_sig::verify(pk.pq_pk.as_ref(), &transcript, pk.pq_signature.as_ref()) {
        bail!("CNSA client ML-DSA signature failed");
    }
    let shared = kem::decapsulate(&kem_sk, pk.kem_ciphertext.as_ref())?;
    let t = KxTranscript {
        initiator_pk: &[],
        responder_pk: &[],
        advertised: 3,
        picked: 3,
        kem_shared: Some(&shared),
        pairing_key: Some(pairing_key.trim().as_bytes()),
        cnsa_transcript: Some(&transcript),
    };
    stream.set_negotiated_key(zero_key(), false, &t)?;
    timeout(CONNECT_TIMEOUT, stream.send(&Message::new())).await??;
    log::info!("CNSA v3 direct handshake completed");
    Ok(())
}

pub async fn client_handshake(peer: &str, pairing_key: &str, stream: &mut Stream) -> ResultType<()> {
    if pairing_key.trim().is_empty() {
        bail!("CNSA direct mode requires a pairing key");
    }
    require_pairing_key(pairing_key)?;
    let msg = read_msg(stream).await?;
    let Some(message::Union::SignedId(si)) = msg.union else {
        bail!("CNSA handshake expected a signed identity");
    };
    if si.id_pk.is_empty() || si.pq_signature.is_empty() {
        bail!("CNSA peer did not send a v3 identity");
    }
    let id_pk_bytes = si.id_pk.to_vec();
    let id_pk = IdPk::parse_from_bytes(&id_pk_bytes)?;
    if id_pk.kx_version != 3 || id_pk.kem_pk.is_empty() || id_pk.pq_pk.is_empty() {
        bail!("CNSA peer is not v3");
    }
    if !hbb_common::pq_sig::verify(id_pk.pq_pk.as_ref(), &id_pk_bytes, si.pq_signature.as_ref()) {
        bail!("CNSA server ML-DSA signature failed");
    }
    // TOFU: pin the server's ML-DSA identity per peer address. The first contact records the
    // key; later contacts must present exactly the same one. A new pin is only persisted after
    // the server proves it derived the same session key.
    let encoded = crate::encode64(id_pk.pq_pk.as_ref());
    let mut pins = parse_pins(&LocalConfig::get_option(TRUSTED_PEERS));
    let new_pin = check_pin(&mut pins, peer, &encoded)?;
    let (kem_ciphertext, shared) = kem::encapsulate(id_pk.kem_pk.as_ref())?;
    let (pq_sk, pq_pk) = Config::get_pq_key_pair();
    let transcript = transcript(&id_pk_bytes, &kem_ciphertext, &pq_pk);
    let pq_signature = hbb_common::pq_sig::sign(&pq_sk, &transcript)?;
    let mut msg = Message::new();
    msg.set_public_key(PublicKey {
        kx_version: 3,
        kem_ciphertext: kem_ciphertext.into(),
        pq_pk: pq_pk.into(),
        pq_signature: pq_signature.into(),
        ..Default::default()
    });
    timeout(CONNECT_TIMEOUT, stream.send(&msg)).await??;
    let t = KxTranscript {
        initiator_pk: &[],
        responder_pk: &[],
        advertised: 3,
        picked: 3,
        kem_shared: Some(&shared),
        pairing_key: Some(pairing_key.trim().as_bytes()),
        cnsa_transcript: Some(&transcript),
    };
    stream.set_negotiated_key(zero_key(), true, &t)?;
    let confirmation = read_msg(stream).await?;
    if confirmation != Message::new() {
        bail!("CNSA server key confirmation failed");
    }
    if new_pin {
        LocalConfig::set_option(TRUSTED_PEERS.to_owned(), serde_json::to_string(&pins)?);
        log::info!("Pinned CNSA direct peer {peer}");
    }
    log::info!("CNSA v3 direct handshake to {peer} completed");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcript_binds_identity_kem_and_client_key() {
        let id = b"id-pk";
        let kem = b"kem-ciphertext";
        let pk = b"client-pq-pk";
        let a = transcript(id, kem, pk);
        assert_eq!(a, transcript(id, kem, pk));
        assert_ne!(a, transcript(id, b"other-kem", pk));
        assert_ne!(a, transcript(id, kem, b"other-pk"));
    }

    #[test]
    fn first_pin_is_accepted_and_stored() {
        let mut pins = parse_pins("");
        assert!(check_pin(&mut pins, "10.0.0.1:21118", "pk-a").unwrap());
        assert_eq!(pins.get("10.0.0.1:21118").map(String::as_str), Some("pk-a"));
    }

    #[test]
    fn same_key_is_accepted() {
        let mut pins = parse_pins(r#"{"10.0.0.1:21118":"pk-a"}"#);
        assert!(!check_pin(&mut pins, "10.0.0.1:21118", "pk-a").unwrap());
        assert_eq!(pins.len(), 1);
    }

    #[test]
    fn changed_key_is_rejected() {
        let mut pins = parse_pins(r#"{"10.0.0.1:21118":"pk-a"}"#);
        assert!(check_pin(&mut pins, "10.0.0.1:21118", "pk-b").is_err());
        assert_eq!(pins.get("10.0.0.1:21118").map(String::as_str), Some("pk-a"));
    }

    #[test]
    fn malformed_pin_map_is_treated_as_empty() {
        let mut pins = parse_pins("not json");
        assert!(pins.is_empty());
        assert!(check_pin(&mut pins, "10.0.0.1:21118", "pk-a").unwrap());
    }

    #[test]
    fn pairing_key_requires_base64_of_32_bytes() {
        // 32 raw bytes.
        assert!(require_pairing_key("AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=").is_ok());
        // 31 raw bytes.
        assert!(require_pairing_key("AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHg==").is_err());
        assert!(require_pairing_key("strict-cnsa-test-pairing-key").is_err());
        assert!(require_pairing_key("").is_err());
    }
}

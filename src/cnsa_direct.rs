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
    config::{Config, CONNECT_TIMEOUT, READ_TIMEOUT},
    kem, log,
    protobuf::Message as _,
    rendezvous_proto::IdPk,
    sodiumoxide::crypto::secretbox,
    tcp::KxTranscript,
    timeout,
    ResultType, Stream,
};
use sha2::{Digest, Sha384};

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
    log::info!("CNSA v3 direct handshake completed");
    Ok(())
}

pub async fn client_handshake(peer: &str, pairing_key: &str, stream: &mut Stream) -> ResultType<()> {
    if pairing_key.trim().is_empty() {
        bail!("CNSA direct mode requires a pairing key");
    }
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
}

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

use crate::{Key, SecretError};

pub const PREFIX: &str = "enc:v1:";
const NONCE_LEN: usize = 12;

pub fn is_sealed(value: &str) -> bool {
    value.starts_with(PREFIX)
}

pub fn field_aad(profile_id: &str, field: &str) -> String {
    format!("{profile_id}/field/{field}")
}

pub fn cookie_aad(profile_id: &str, cookie: &str) -> String {
    format!("{profile_id}/cookie/{cookie}")
}

fn cipher(key: &Key) -> Result<Aes256Gcm, SecretError> {
    Aes256Gcm::new_from_slice(key.as_bytes()).map_err(|_| SecretError::Malformed("credentials key must be 32 bytes".into()))
}

pub fn seal(key: &Key, aad: &str, plain: &str) -> Result<String, SecretError> {
    if plain.is_empty() {
        return Ok(String::new());
    }
    let mut nonce = [0u8; NONCE_LEN];
    getrandom::fill(&mut nonce).map_err(|err| SecretError::Io(format!("random nonce: {err}")))?;
    seal_with_nonce(key, aad, plain, &nonce)
}

pub(crate) fn seal_with_nonce(key: &Key, aad: &str, plain: &str, nonce: &[u8; NONCE_LEN]) -> Result<String, SecretError> {
    let nonce_ref = <&Nonce<_>>::try_from(&nonce[..]).map_err(|_| SecretError::Malformed("nonce".into()))?;
    let sealed = cipher(key)?
        .encrypt(nonce_ref, Payload { msg: plain.as_bytes(), aad: aad.as_bytes() })
        .map_err(|_| SecretError::Malformed("encryption failed".into()))?;
    let mut out = Vec::with_capacity(NONCE_LEN + sealed.len());
    out.extend_from_slice(nonce);
    out.extend_from_slice(&sealed);
    Ok(format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(out)))
}

pub fn open(key: &Key, aad: &str, sealed: &str) -> Result<String, SecretError> {
    if sealed.is_empty() {
        return Ok(String::new());
    }
    let encoded = sealed.strip_prefix(PREFIX).ok_or(SecretError::NotSealed)?;
    let raw = URL_SAFE_NO_PAD.decode(encoded).map_err(|err| SecretError::Malformed(format!("sealed value: {err}")))?;
    if raw.len() < NONCE_LEN {
        return Err(SecretError::Malformed("ciphertext too short".into()));
    }
    let (nonce, body) = raw.split_at(NONCE_LEN);
    let nonce = <&Nonce<_>>::try_from(nonce).map_err(|_| SecretError::Malformed("nonce".into()))?;
    let plain = cipher(key)?.decrypt(nonce, Payload { msg: body, aad: aad.as_bytes() }).map_err(|_| SecretError::KeyMismatch)?;
    String::from_utf8(plain).map_err(|_| SecretError::Malformed("decrypted value is not UTF-8".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> Key {
        let mut bytes = [0u8; 32];
        for (index, byte) in bytes.iter_mut().enumerate() {
            *byte = index as u8;
        }
        Key::from_bytes(bytes)
    }

    const GO_SEALED: &str = "enc:v1:CQgHBgUEAwIBAAsMU5Ovi6nPpE0rMikeiL_tEbIlo_Ryn6_QmscjrA";

    #[test]
    fn opens_values_sealed_by_the_go_daemon() {
        assert_eq!(open(&key(), &field_aad("cred_123", "token"), GO_SEALED).expect("opens"), "s3cr3t-token");
    }

    #[test]
    fn sealing_with_the_go_nonce_reproduces_the_go_output() {
        let nonce = [9, 8, 7, 6, 5, 4, 3, 2, 1, 0, 11, 12];
        assert_eq!(seal_with_nonce(&key(), "cred_123/field/token", "s3cr3t-token", &nonce).expect("seals"), GO_SEALED);
    }

    #[test]
    fn round_trip_with_random_nonces() {
        let first = seal(&key(), "a", "hello").expect("seals");
        let second = seal(&key(), "a", "hello").expect("seals");
        assert!(is_sealed(&first));
        assert_ne!(first, second);
        assert_eq!(open(&key(), "a", &first).expect("opens"), "hello");
    }

    #[test]
    fn wrong_aad_or_key_is_a_mismatch() {
        let sealed = seal(&key(), "cred/field/a", "x").expect("seals");
        assert_eq!(open(&key(), "cred/field/b", &sealed), Err(SecretError::KeyMismatch));
        assert_eq!(open(&Key::from_bytes([7; 32]), "cred/field/a", &sealed), Err(SecretError::KeyMismatch));
    }

    #[test]
    fn empty_and_plain_values() {
        assert_eq!(seal(&key(), "a", "").expect("empty"), "");
        assert_eq!(open(&key(), "a", "").expect("empty"), "");
        assert_eq!(open(&key(), "a", "plaintext"), Err(SecretError::NotSealed));
        assert!(matches!(open(&key(), "a", "enc:v1:AAAA"), Err(SecretError::Malformed(_))));
    }

    #[test]
    fn aad_helpers_match_go() {
        assert_eq!(field_aad("p1", "token"), "p1/field/token");
        assert_eq!(cookie_aad("p1", "sid"), "p1/cookie/sid");
    }
}

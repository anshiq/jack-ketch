mod keychain;
mod manager;
mod seal;

pub use keychain::{CommandOutput, CommandRunner, Keychain, KeychainOs, SystemRunner};
pub use manager::{Backend, KeyManager, KeystoreStatus, SettingStore};
pub use seal::{PREFIX, cookie_aad, field_aad, is_sealed, open, seal};

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SecretError {
    #[error("value is not encrypted")]
    NotSealed,
    #[error("cannot decrypt: the credentials key does not match")]
    KeyMismatch,
    #[error("malformed {0}")]
    Malformed(String),
    #[error("credentials key not found")]
    KeyNotFound,
    #[error("credentials key is unavailable: {0}")]
    KeyUnavailable(String),
    #[error("{0}")]
    Io(String),
    #[error("settings: {0}")]
    Settings(String),
    #[error("{0}")]
    Invalid(String),
}

#[derive(Clone, PartialEq, Eq)]
pub struct Key([u8; 32]);

impl Key {
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub fn generate() -> Result<Self, SecretError> {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).map_err(|err| SecretError::Io(format!("random key: {err}")))?;
        Ok(Self(bytes))
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    pub fn to_hex(&self) -> String {
        hex::encode(self.0)
    }

    pub fn from_hex(text: &str) -> Result<Self, SecretError> {
        let bytes = hex::decode(text.trim()).map_err(|_| SecretError::Malformed("stored credentials key".into()))?;
        let bytes: [u8; 32] = bytes.try_into().map_err(|_| SecretError::Malformed("stored credentials key".into()))?;
        Ok(Self(bytes))
    }
}

impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Key(<redacted>)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trip_and_validation() {
        let key = Key::generate().expect("random");
        assert_eq!(Key::from_hex(&format!("{}\n", key.to_hex())).expect("parses"), key);
        assert!(Key::from_hex("abcd").is_err());
        assert!(Key::from_hex("zz").is_err());
    }

    #[test]
    fn debug_never_prints_key_material() {
        assert_eq!(format!("{:?}", Key::from_bytes([1; 32])), "Key(<redacted>)");
    }
}

//! Private keys kept with the program's other data.

use serde::{Deserialize, Serialize};

use super::{Secret, SecretError, new_id};
use crate::keys::{KeyError, KeyPair};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StoredKey {
    pub id: String,
    pub name: String,
    /// The public half as in `authorized_keys`. Use [`StoredKey::public_line`] to show it.
    pub public: String,
    /// The private half in OpenSSH's format, without a passphrase of its own.
    pub secret: Option<Secret>,
}

impl StoredKey {
    pub fn new(name: &str, pair: &KeyPair) -> Result<Self, String> {
        let text = pair.private_text().map_err(|e| e.to_string())?;
        let secret = Secret::new(&text).map_err(|e| e.to_string())?;
        Ok(Self { id: new_id(), name: name.into(), public: pair.public_line(), secret: Some(secret) })
    }

    pub fn open(&self) -> Result<KeyPair, KeyError> {
        let secret = self.secret.as_ref().ok_or(SecretError::Reveal)?;
        Ok(KeyPair::from_text(&secret.reveal()?)?.named(&self.name))
    }

    /// The line for `authorized_keys`. It ends with the comment, or else with the name the key has
    /// now.
    pub fn public_line(&self) -> String {
        match self.public.split_whitespace().count() {
            2 => format!("{} {}", self.public.trim_end(), self.name),
            _ => self.public.clone(),
        }
    }

    pub fn fingerprint(&self) -> String {
        russh::keys::PublicKey::from_openssh(&self.public)
            .map(|k| k.fingerprint(russh::keys::HashAlg::Sha256).to_string())
            .unwrap_or_default()
    }

    pub fn kind(&self) -> &str {
        self.public.split(' ').next().unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::{KeyKind, generate};

    #[test]
    fn a_key_ends_with_its_name_or_its_own_comment() {
        let mut key = StoredKey::new("my key", &generate(KeyKind::Ed25519, "", None).unwrap()).unwrap();
        assert!(key.public_line().ends_with(" my key"));
        key.name = "other".into();
        assert!(key.public_line().ends_with(" other"));
        // Exported, both files say the same.
        let pair = key.open().unwrap();
        assert_eq!(pair.public_line(), key.public_line());
        assert_eq!(KeyPair::from_text(&pair.private_text().unwrap()).unwrap().comment(), "other");
        let key = StoredKey::new("my key", &generate(KeyKind::Ed25519, "me@pc", None).unwrap()).unwrap();
        assert!(key.public_line().ends_with(" me@pc"));
        assert_eq!(key.open().unwrap().public_line(), key.public_line());
    }
}

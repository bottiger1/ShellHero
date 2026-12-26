//! Private keys kept with the program's other data.

use serde::{Deserialize, Serialize};

use super::{Secret, SecretError, new_id};
use crate::keys::{KeyError, KeyPair};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StoredKey {
    pub id: String,
    pub name: String,
    /// The public half with its comment, as in `authorized_keys`.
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
        KeyPair::from_text(&secret.reveal()?)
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

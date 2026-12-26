//! The optional master password.
//!
//! Secrets are encrypted with a random key. That key is saved encrypted with one made from the
//! password, so the password can change without touching the secrets.

use std::sync::{PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use aes_gcm::{Aes256Gcm, KeyInit, Nonce, aead::Aead};
use argon2::{Algorithm, Argon2, Params, Version};
use base64::{Engine, prelude::BASE64_STANDARD};
use serde::{Deserialize, Serialize};
use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
use zeroize::Zeroizing;

use super::{Secret, SecretError};

pub const SHORTEST: usize = 8;

type Key = Zeroizing<[u8; 32]>;

/// Connections run on their own threads and need to read secrets, so the key is here for all.
struct Vault {
    key: Option<Key>,
    /// Whether new secrets use it. Off after the master password was removed: open tabs may still
    /// hold secrets that need the key.
    seals: bool,
}

static VAULT: RwLock<Vault> = RwLock::new(Vault { key: None, seals: false });

fn vault() -> RwLockReadGuard<'static, Vault> {
    VAULT.read().unwrap_or_else(PoisonError::into_inner)
}

fn vault_mut() -> RwLockWriteGuard<'static, Vault> {
    VAULT.write().unwrap_or_else(PoisonError::into_inner)
}

fn random<const N: usize>() -> Result<Zeroizing<[u8; N]>, MasterError> {
    let mut bytes = Zeroizing::new([0; N]);
    unsafe { BCryptGenRandom(None, &mut *bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }
        .ok()
        .map_err(|_| MasterError::Failed)?;
    Ok(bytes)
}

fn encrypt(key: &Key, plain: &[u8]) -> Result<Vec<u8>, MasterError> {
    let nonce = random::<12>()?;
    let cipher = Aes256Gcm::new_from_slice(&**key).map_err(|_| MasterError::Failed)?;
    let mut out = nonce.to_vec();
    out.extend(cipher.encrypt(&Nonce::from(*nonce), plain).map_err(|_| MasterError::Failed)?);
    Ok(out)
}

fn decrypt(key: &Key, sealed: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    let (nonce, text) = sealed.split_first_chunk::<12>()?;
    Aes256Gcm::new_from_slice(&**key).ok()?.decrypt(&Nonce::from(*nonce), text).ok().map(Zeroizing::new)
}

/// Nothing when there is no master password.
pub(super) fn seal(plain: &[u8]) -> Option<Vec<u8>> {
    let vault = vault();
    let key = vault.key.as_ref().filter(|_| vault.seals)?;
    encrypt(key, plain).ok()
}

pub(super) fn open(sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>, SecretError> {
    decrypt(vault().key.as_ref().ok_or(SecretError::Locked)?, sealed).ok_or(SecretError::Reveal)
}

pub(super) fn is_open() -> bool {
    vault().key.is_some()
}

pub(super) fn seals() -> bool {
    let vault = vault();
    vault.seals && vault.key.is_some()
}

/// Stops using the key for new secrets.
pub(super) fn retire() {
    vault_mut().seals = false;
}

fn use_key(key: Key) {
    *vault_mut() = Vault { key: Some(key), seals: true };
}

#[derive(Debug, thiserror::Error)]
pub enum MasterError {
    #[error("The master password is wrong.")]
    Wrong,
    #[error("Use at least {SHORTEST} characters.")]
    TooShort,
    #[error("What is saved about the master password is damaged.")]
    Damaged,
    #[error("There is a master password already.")]
    AlreadySet,
    #[error("The master password could not be set up.")]
    Failed,
}

/// What is saved about the master password. Never the password itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Master {
    salt: String,
    /// The cost of trying one password: KiB of memory, and how often it is gone through.
    memory: u32,
    passes: u32,
    /// The key for the secrets, encrypted with the password.
    key: String,
    /// Off: this PC remembers it, and only other PCs ask.
    pub ask_always: bool,
    /// The key for the secrets, encrypted by Windows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    remembered: Option<Secret>,
}

impl Master {
    const MEMORY: u32 = 64 * 1024;
    const PASSES: u32 = 3;

    fn stretch(&self, password: &str) -> Result<Key, MasterError> {
        let salt = BASE64_STANDARD.decode(&self.salt).map_err(|_| MasterError::Damaged)?;
        // A damaged file must not use up all memory or take forever.
        if self.memory > 1024 * 1024 || self.passes > 100 {
            return Err(MasterError::Damaged);
        }
        let params = Params::new(self.memory, self.passes, 1, Some(32)).map_err(|_| MasterError::Damaged)?;
        let mut key = Zeroizing::new([0; 32]);
        Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
            .hash_password_into(password.as_bytes(), &salt, &mut *key)
            .map_err(|_| MasterError::Damaged)?;
        Ok(key)
    }

    fn wrap(password: &str, key: &Key, ask_always: bool) -> Result<Self, MasterError> {
        if password.chars().count() < SHORTEST {
            return Err(MasterError::TooShort);
        }
        let mut this = Self {
            salt: BASE64_STANDARD.encode(*random::<16>()?),
            memory: Self::MEMORY,
            passes: Self::PASSES,
            key: String::new(),
            ask_always,
            remembered: None,
        };
        this.key = BASE64_STANDARD.encode(encrypt(&this.stretch(password)?, &**key)?);
        this.remember(key)?;
        Ok(this)
    }

    // By value would leave a copy of the key behind.
    #[allow(clippy::needless_borrows_for_generic_args)]
    fn remember(&mut self, key: &Key) -> Result<(), MasterError> {
        self.remembered = if self.ask_always {
            None
        } else {
            let text = Zeroizing::new(BASE64_STANDARD.encode(&**key));
            Some(Secret::by_windows(&text).map_err(|_| MasterError::Failed)?)
        };
        Ok(())
    }

    /// Starts using a new master password.
    pub(super) fn create(password: &str, ask_always: bool) -> Result<Self, MasterError> {
        let key = random::<32>()?;
        let this = Self::wrap(password, &key, ask_always)?;
        use_key(key);
        Ok(this)
    }

    /// The same secrets with another password.
    pub(super) fn change(&mut self, password: &str) -> Result<(), MasterError> {
        let vault = vault();
        *self = Self::wrap(password, vault.key.as_ref().ok_or(MasterError::Failed)?, self.ask_always)?;
        Ok(())
    }

    pub(super) fn set_ask_always(&mut self, on: bool) -> Result<(), MasterError> {
        let vault = vault();
        self.ask_always = on;
        self.remember(vault.key.as_ref().ok_or(MasterError::Failed)?)
    }

    fn unwrap(&self, password: &str) -> Result<Key, MasterError> {
        let sealed = BASE64_STANDARD.decode(&self.key).map_err(|_| MasterError::Damaged)?;
        let plain = decrypt(&self.stretch(password)?, &sealed).ok_or(MasterError::Wrong)?;
        Ok(Zeroizing::new(plain.as_slice().try_into().map_err(|_| MasterError::Damaged)?))
    }

    /// Whether this is the password.
    pub(super) fn check(&self, password: &str) -> Result<(), MasterError> {
        self.unwrap(password).map(drop)
    }

    pub(super) fn unlock(&mut self, password: &str) -> Result<(), MasterError> {
        let key = self.unwrap(password)?;
        // This may be another PC than the one that remembered it.
        self.remember(&key)?;
        use_key(key);
        Ok(())
    }

    /// Unlocks without the password if this PC remembers it.
    pub(super) fn unlock_remembered(&self) -> bool {
        let key = self.remembered.as_ref().filter(|s| !self.ask_always && !s.needs_master()).and_then(|s| {
            let key = BASE64_STANDARD.decode(s.reveal().ok()?.as_bytes()).map(Zeroizing::new).ok()?;
            Some(Zeroizing::new(<[u8; 32]>::try_from(key.as_slice()).ok()?))
        });
        key.map(use_key).is_some()
    }
}

//! Passwords and private keys, encrypted by Windows for the current user or with the master password.

use base64::{Engine, prelude::BASE64_STANDARD};
use serde::{Deserialize, Serialize};
use windows::Win32::{
    Foundation::{HLOCAL, LocalFree},
    Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    },
};
use zeroize::{Zeroize, Zeroizing};

use super::master;

/// What is encrypted with the master password starts with this, which base64 cannot contain.
const MASTER: &str = "m1:";

/// An encrypted secret. Without a master password only this Windows account on this PC can reveal it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    #[error("Windows could not encrypt the password: {0}")]
    Protect(windows::core::Error),
    #[error("this saved password cannot be read. It was probably saved by another Windows account or on another PC")]
    Reveal,
    #[error("it is locked with the master password")]
    Locked,
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("***")
    }
}

fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr().cast_mut() }
}

/// Copies and releases memory that Windows allocated.
unsafe fn take(out: CRYPT_INTEGER_BLOB) -> Zeroizing<Vec<u8>> {
    if out.pbData.is_null() {
        return Zeroizing::default();
    }
    unsafe {
        let bytes = std::slice::from_raw_parts_mut(out.pbData, out.cbData as usize);
        let copy = Zeroizing::new(bytes.to_vec());
        bytes.zeroize();
        LocalFree(Some(HLOCAL(out.pbData.cast())));
        copy
    }
}

impl Secret {
    /// Uses the master password when there is one.
    pub fn new(plain: &str) -> Result<Self, SecretError> {
        match master::seal(plain.as_bytes()) {
            Some(sealed) => Ok(Self(format!("{MASTER}{}", BASE64_STANDARD.encode(sealed)))),
            None => Self::by_windows(plain),
        }
    }

    pub fn needs_master(&self) -> bool {
        self.0.starts_with(MASTER)
    }

    /// Always encrypted by Windows.
    pub(super) fn by_windows(plain: &str) -> Result<Self, SecretError> {
        let mut out = CRYPT_INTEGER_BLOB::default();
        unsafe {
            CryptProtectData(
                &blob(plain.as_bytes()),
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
            .map_err(SecretError::Protect)?;
            Ok(Self(BASE64_STANDARD.encode(&*take(out))))
        }
    }

    pub fn reveal(&self) -> Result<Zeroizing<String>, SecretError> {
        if let Some(sealed) = self.0.strip_prefix(MASTER) {
            let sealed = BASE64_STANDARD.decode(sealed).map_err(|_| SecretError::Reveal)?;
            let plain = master::open(&sealed)?;
            return Ok(Zeroizing::new(std::str::from_utf8(&plain).map_err(|_| SecretError::Reveal)?.to_owned()));
        }
        let data = BASE64_STANDARD.decode(&self.0).map_err(|_| SecretError::Reveal)?;
        let mut out = CRYPT_INTEGER_BLOB::default();
        let plain = unsafe {
            CryptUnprotectData(
                &blob(&data),
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
            .map_err(|_| SecretError::Reveal)?;
            take(out)
        };
        let text = std::str::from_utf8(&plain).map_err(|_| SecretError::Reveal)?;
        Ok(Zeroizing::new(text.to_owned()))
    }
}

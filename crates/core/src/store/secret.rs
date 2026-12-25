//! Passwords and passphrases, encrypted by Windows for the current user.

use base64::{Engine, prelude::BASE64_STANDARD};
use serde::{Deserialize, Serialize};
use windows::Win32::{
    Foundation::{HLOCAL, LocalFree},
    Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    },
};
use zeroize::{Zeroize, Zeroizing};

/// An encrypted secret. Only this Windows account on this PC can reveal it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    #[error("Windows could not encrypt the password: {0}")]
    Protect(windows::core::Error),
    #[error("this saved password cannot be read. It was probably saved by another Windows account or on another PC")]
    Reveal,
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
    pub fn new(plain: &str) -> Result<Self, SecretError> {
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

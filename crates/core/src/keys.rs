//! Making, converting and reading SSH keys. OpenSSH is the only format used for connecting.

use std::{
    fs::{self, File},
    io::Write,
    os::windows::io::FromRawHandle,
    path::{Path, PathBuf},
};

use russh::keys::{
    Algorithm, HashAlg, PrivateKey, decode_secret_key,
    key::safe_rng,
    ssh_key::{
        self, LineEnding,
        private::{KeypairData, RsaKeypair},
    },
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, GENERIC_WRITE, HANDLE, HLOCAL, LocalFree},
        Security::{
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            },
            GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY,
            TOKEN_USER, TokenUser,
        },
        Storage::FileSystem::{CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_NONE},
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    },
    core::{HSTRING, PWSTR},
};
use zeroize::Zeroizing;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyKind {
    Ed25519,
    Rsa4096,
}

#[derive(Debug, thiserror::Error)]
pub enum KeyError {
    #[error("this key is protected by a passphrase")]
    NeedsPassphrase,
    #[error("the passphrase is wrong")]
    WrongPassphrase,
    #[error("{} already exists. Choose another name", .0.display())]
    Exists(PathBuf),
    #[error("this is a PuTTY key (.ppk). Convert it to OpenSSH first")]
    IsPpk,
    #[error("this is not a key this app can read")]
    Unreadable,
    #[error("this kind of key is not supported")]
    Unsupported,
    #[error("{0}")]
    Secret(#[from] crate::store::SecretError),
    #[error("cannot use {}: {source}", path.display())]
    Io { path: PathBuf, source: std::io::Error },
}

pub struct KeyPair {
    key: PrivateKey,
    /// Kept apart because encrypting a key hides its comment.
    comment: String,
}

fn read(path: &Path) -> Result<Zeroizing<String>, KeyError> {
    let bytes = fs::read(path)
        .map(Zeroizing::new)
        .map_err(|source| KeyError::Io { path: path.into(), source })?;
    // Old PuTTY comments may be in a local code page, so do not insist on UTF-8.
    Ok(Zeroizing::new(String::from_utf8_lossy(&bytes).into_owned()))
}

fn looks_like_ppk(text: &str) -> bool {
    text.trim_start().starts_with("PuTTY-User-Key-File-")
}

pub fn is_ppk(path: &Path) -> bool {
    read(path).is_ok_and(|text| looks_like_ppk(&text))
}

impl From<PrivateKey> for KeyPair {
    fn from(key: PrivateKey) -> Self {
        let comment = String::from_utf8_lossy(key.comment().as_bytes()).into_owned();
        Self { key, comment }
    }
}

fn protect(key: PrivateKey, passphrase: Option<&str>) -> Result<KeyPair, KeyError> {
    let mut pair = KeyPair::from(key);
    if let Some(p) = passphrase.filter(|p| !p.is_empty()) {
        pair.key = pair.key.encrypt(&mut safe_rng(), p).map_err(|_| KeyError::Unsupported)?;
    }
    Ok(pair)
}

/// Makes a new key. RSA can take several seconds.
pub fn generate(kind: KeyKind, comment: &str, passphrase: Option<&str>) -> Result<KeyPair, KeyError> {
    let data = match kind {
        KeyKind::Ed25519 => PrivateKey::random(&mut safe_rng(), Algorithm::Ed25519)
            .map(|k| k.key_data().clone()),
        KeyKind::Rsa4096 => RsaKeypair::random(&mut safe_rng(), 4096).map(KeypairData::from),
    };
    let key = data.and_then(|d| PrivateKey::new(d, comment)).map_err(|_| KeyError::Unsupported)?;
    protect(key, passphrase)
}

/// Reads a PuTTY key, version 2 or 3. The file is not changed.
pub fn convert_ppk(path: &Path, old: Option<&str>, new: Option<&str>) -> Result<KeyPair, KeyError> {
    let text = read(path)?;
    if !looks_like_ppk(&text) {
        return Err(KeyError::Unreadable);
    }
    let encrypted = text
        .lines()
        .find_map(|l| l.strip_prefix("Encryption:"))
        .is_some_and(|v| v.trim() != "none");
    let old = old.filter(|p| encrypted && !p.is_empty()).map(str::to_owned);
    if encrypted && old.is_none() {
        return Err(KeyError::NeedsPassphrase);
    }
    let key = PrivateKey::from_ppk(text.as_str(), old).map_err(|e| match e {
        ssh_key::Error::AlgorithmUnknown | ssh_key::Error::AlgorithmUnsupported { .. } => {
            KeyError::Unsupported
        }
        _ if encrypted => KeyError::WrongPassphrase,
        _ => KeyError::Unreadable,
    })?;
    protect(key, new)
}

/// Loads a key for logging in.
pub fn load_private(path: &Path, passphrase: Option<&str>) -> Result<PrivateKey, KeyError> {
    let text = read(path)?;
    if looks_like_ppk(&text) {
        return Err(KeyError::IsPpk);
    }
    if let Ok(key) = PrivateKey::from_openssh(text.as_bytes()) {
        if !key.is_encrypted() {
            return Ok(key);
        }
        let passphrase = passphrase.ok_or(KeyError::NeedsPassphrase)?;
        return key.decrypt(passphrase).map_err(|_| KeyError::WrongPassphrase);
    }
    // Older PEM formats.
    match decode_secret_key(&text, passphrase) {
        Ok(key) => Ok(key),
        Err(russh::keys::Error::KeyIsEncrypted) => Err(KeyError::NeedsPassphrase),
        Err(_) if passphrase.is_some() => Err(KeyError::WrongPassphrase),
        Err(_) if text.contains("ENCRYPTED") => Err(KeyError::NeedsPassphrase),
        Err(_) => Err(KeyError::Unreadable),
    }
}

/// Opens a key to show its public half. Only older formats need the passphrase for this.
pub fn inspect(path: &Path, passphrase: Option<&str>) -> Result<KeyPair, KeyError> {
    let text = read(path)?;
    if looks_like_ppk(&text) {
        return Err(KeyError::IsPpk);
    }
    match PrivateKey::from_openssh(text.as_bytes()) {
        Ok(key) => Ok(key.into()),
        Err(_) => match load_private(path, None) {
            Err(KeyError::NeedsPassphrase) if passphrase.is_some() => load_private(path, passphrase),
            result => result,
        }
        .map(KeyPair::from),
    }
}

/// Opens any key file: OpenSSH's, older ones and PuTTY's. The result has no passphrase.
pub fn read_any(path: &Path, passphrase: Option<&str>) -> Result<KeyPair, KeyError> {
    let passphrase = passphrase.filter(|p| !p.is_empty());
    if is_ppk(path) { convert_ppk(path, passphrase, None) } else { load_private(path, passphrase).map(KeyPair::from) }
}

impl KeyPair {
    pub fn from_text(text: &str) -> Result<Self, KeyError> {
        PrivateKey::from_openssh(text.as_bytes()).map(Self::from).map_err(|_| KeyError::Unreadable)
    }

    /// OpenSSH's format.
    pub fn private_text(&self) -> Result<Zeroizing<String>, KeyError> {
        self.key.to_openssh(LineEnding::LF).map_err(|_| KeyError::Unsupported)
    }

    /// The same key, needing a passphrase if one is given.
    pub fn with_passphrase(self, passphrase: Option<&str>) -> Result<Self, KeyError> {
        protect(self.key, passphrase)
    }

    pub fn into_private(self) -> PrivateKey {
        self.key
    }

    /// The line that goes into a server's `authorized_keys`.
    pub fn public_line(&self) -> String {
        let mut public = self.key.public_key().clone();
        public.set_comment(self.comment.as_str());
        public.to_openssh().unwrap_or_default().trim_end().to_owned()
    }

    pub fn fingerprint(&self) -> String {
        self.key.public_key().fingerprint(HashAlg::Sha256).to_string()
    }

    /// Names it, unless it already has a comment.
    pub fn named(mut self, name: &str) -> Self {
        if self.comment.trim().is_empty() {
            self.comment = name.into();
            self.key.set_comment(name);
        }
        self
    }

    pub fn comment(&self) -> &str {
        &self.comment
    }

    /// Saves `path` and `path.pub`. Never replaces a file.
    pub fn save_new(&self, path: &Path) -> Result<(), KeyError> {
        let mut public = path.as_os_str().to_owned();
        public.push(".pub");
        let public = PathBuf::from(public);
        for p in [path, &public] {
            if p.exists() {
                return Err(KeyError::Exists(p.into()));
            }
        }
        let text = self.private_text()?;
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(|source| KeyError::Io { path: dir.into(), source })?;
        }
        write_new(path, text.as_bytes(), true)?;
        write_new(&public, format!("{}\n", self.public_line()).as_bytes(), false)
    }
}

fn write_new(path: &Path, data: &[u8], private: bool) -> Result<(), KeyError> {
    let io = |source| KeyError::Io { path: path.into(), source };
    let mut file = if private { create_private(path) } else { File::create_new(path) }.map_err(|e| {
        match e.kind() {
            std::io::ErrorKind::AlreadyExists => KeyError::Exists(path.into()),
            _ => io(e),
        }
    })?;
    if let Err(e) = file.write_all(data).and_then(|()| file.sync_all()) {
        drop(file);
        // This file was created a moment ago by this function and is incomplete.
        let _ = fs::remove_file(path);
        return Err(io(e));
    }
    Ok(())
}

fn current_user_sid() -> windows::core::Result<String> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
        // u64 keeps the buffer aligned for TOKEN_USER.
        let mut buffer = [0u64; 32];
        let mut used = 0;
        let got = GetTokenInformation(
            token,
            TokenUser,
            Some(buffer.as_mut_ptr().cast()),
            size_of_val(&buffer) as u32,
            &mut used,
        );
        let _ = CloseHandle(token);
        got?;
        let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
        let mut text = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut text)?;
        let sid = text.to_string();
        LocalFree(Some(HLOCAL(text.0.cast())));
        Ok(sid?)
    }
}

/// Creates a file that only this user and Windows itself can open, which is what OpenSSH
/// insists on. The restriction is there from the start, so nobody can open it in between.
fn create_private(path: &Path) -> std::io::Result<File> {
    let sid = current_user_sid()?;
    let rules = HSTRING::from(format!("D:P(A;;FA;;;{sid})(A;;FA;;;SY)"));
    unsafe {
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(&rules, 1, &mut descriptor, None)?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        let handle = CreateFileW(
            &HSTRING::from(path),
            GENERIC_WRITE.0,
            FILE_SHARE_NONE,
            Some(&attributes),
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            None,
        );
        // Read the error before LocalFree can change it.
        let handle = handle.map_err(|_| std::io::Error::last_os_error());
        LocalFree(Some(HLOCAL(descriptor.0)));
        Ok(File::from_raw_handle(handle?.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    const PASS: &str = "123";

    fn data(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(name)
    }

    /// Asks Windows' own OpenSSH for the public half, which also checks file permissions.
    fn keygen(path: &Path, pass: &str) -> String {
        let out = Command::new("C:/Windows/System32/OpenSSH/ssh-keygen.exe")
            .args(["-y", "-P", pass, "-f"])
            .arg(path)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    }

    fn body(line: &str) -> &str {
        line.split_whitespace().nth(1).unwrap()
    }

    #[test]
    fn generated_keys_work_in_openssh() {
        let dir = tempfile::tempdir().unwrap();
        for (kind, pass) in [
            (KeyKind::Ed25519, ""),
            (KeyKind::Ed25519, "påss word"),
            (KeyKind::Rsa4096, ""),
        ] {
            let path = dir.path().join(format!("{kind:?}{}", pass.len()));
            let key = generate(kind, "me@pc", Some(pass)).unwrap();
            key.save_new(&path).unwrap();
            assert_eq!(body(&keygen(&path, pass)), body(&key.public_line()));
            assert!(key.public_line().ends_with("me@pc"));
            assert_eq!(fs::read_to_string(path.with_extension("pub")).unwrap().trim(), key.public_line());
            assert_eq!(inspect(&path, None).unwrap().fingerprint(), key.fingerprint());
        }
    }

    #[test]
    fn ppk_versions_2_and_3_convert() {
        let dir = tempfile::tempdir().unwrap();
        for (file, pass, public) in [
            ("id_ed25519.ppk", None, "id_ed25519.pub"),
            ("id_ed25519_enc.ppk", Some(PASS), "id_ed25519.pub"),
            ("id_rsa_3072.ppk", None, "id_rsa_3072.pub"),
            ("id_rsa_3072.ppk2", None, "id_rsa_3072.pub"),
            ("id_rsa_3072_enc.ppk", Some(PASS), "id_rsa_3072.pub"),
            ("id_rsa_3072_enc.ppk2", Some(PASS), "id_rsa_3072.pub"),
        ] {
            let before = fs::read(data(file)).unwrap();
            let out = dir.path().join(file);
            convert_ppk(&data(file), pass, pass).expect(file).save_new(&out).unwrap();
            let expected = fs::read_to_string(data(public)).unwrap();
            assert_eq!(body(&keygen(&out, pass.unwrap_or(""))), body(&expected), "{file}");
            assert_eq!(inspect(&out, None).is_ok_and(|k| k.key.is_encrypted()), pass.is_some());
            assert_eq!(fs::read(data(file)).unwrap(), before);
        }
    }

    #[test]
    fn passphrase_errors_are_specific() {
        let enc = data("id_ed25519_enc.ppk");
        assert!(matches!(convert_ppk(&enc, None, None), Err(KeyError::NeedsPassphrase)));
        assert!(matches!(convert_ppk(&enc, Some("no"), None), Err(KeyError::WrongPassphrase)));

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("k");
        generate(KeyKind::Ed25519, "", Some("yes")).unwrap().save_new(&path).unwrap();
        assert!(matches!(load_private(&path, None), Err(KeyError::NeedsPassphrase)));
        assert!(matches!(load_private(&path, Some("no")), Err(KeyError::WrongPassphrase)));
        assert!(load_private(&path, Some("yes")).is_ok());
        assert!(matches!(load_private(&enc, None), Err(KeyError::IsPpk)));
        fs::write(&path, "hello").unwrap();
        assert!(matches!(load_private(&path, None), Err(KeyError::Unreadable)));
    }

    #[test]
    fn never_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let key = generate(KeyKind::Ed25519, "", None).unwrap();
        for existing in ["a", "b.pub"] {
            fs::write(dir.path().join(existing), "mine").unwrap();
            let target = dir.path().join(existing.trim_end_matches(".pub"));
            assert!(matches!(key.save_new(&target), Err(KeyError::Exists(_))));
            assert_eq!(fs::read_to_string(dir.path().join(existing)).unwrap(), "mine");
        }
        assert!(!dir.path().join("b").exists());
    }

    #[test]
    fn private_file_is_only_for_this_user() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("k");
        generate(KeyKind::Ed25519, "", None).unwrap().save_new(&path).unwrap();
        let out = Command::new("C:/Windows/System32/icacls.exe").arg(&path).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert_eq!(text.matches(":(").count(), 2, "{text}");
        assert!(text.contains("SYSTEM") && !text.contains("(I)"), "{text}");
    }

    #[test]
    fn old_encrypted_keys_show_their_public_half_with_the_passphrase() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old");
        let key = generate(KeyKind::Ed25519, "", None).unwrap();
        let mut pem = Vec::new();
        russh::keys::encode_pkcs8_pem_encrypted(&key.key, b"secret", 100, &mut pem).unwrap();
        fs::write(&path, pem).unwrap();
        assert!(matches!(inspect(&path, None), Err(KeyError::NeedsPassphrase)));
        assert!(matches!(inspect(&path, Some("wrong")), Err(KeyError::WrongPassphrase)));
        assert_eq!(inspect(&path, Some("secret")).unwrap().fingerprint(), key.fingerprint());
    }
}

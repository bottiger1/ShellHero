//! Which server keys the user has accepted. They are kept with the program's other data; OpenSSH's
//! `known_hosts` is only read, once, for the servers that are already saved.

use std::{
    fs, io,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
    time::{SystemTime, UNIX_EPOCH},
};

use base64::{Engine, prelude::BASE64_STANDARD};
use hmac::{Hmac, KeyInit, Mac};
use russh::keys::{Algorithm, HashAlg, PublicKey};
use serde::{Deserialize, Serialize};
use sha1::Sha1;

/// A key that proves who a server is.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HostKey {
    /// As written by [`host_name`].
    pub host: String,
    /// Its kind and the key, as OpenSSH writes them.
    pub key: String,
    /// Never to be accepted.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub revoked: bool,
    /// When it was added, in seconds since 1970.
    pub added: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub used: Option<u64>,
}

impl HostKey {
    fn new(host: &str, port: u16, key: &PublicKey) -> Self {
        let mut key = key.clone();
        key.set_comment("");
        let key = key.to_openssh().map(|k| k.trim().to_owned()).unwrap_or_default();
        Self { host: host_name(host, port), key, revoked: false, added: now(), used: None }
    }

    fn public(&self) -> Option<PublicKey> {
        PublicKey::from_openssh(&self.key).ok()
    }

    pub fn kind(&self) -> &str {
        self.key.split(' ').next().unwrap_or_default()
    }

    pub fn fingerprint(&self) -> String {
        self.public().map(|k| k.fingerprint(HashAlg::Sha256).to_string()).unwrap_or_default()
    }

    /// For how many days it has not been used.
    pub fn idle_days(&self, now: u64) -> u64 {
        now.saturating_sub(self.used.unwrap_or(self.added)) / (24 * 60 * 60)
    }
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    Known,
    Unknown,
    /// The host is known, but not with this key. Holds the fingerprints on record.
    Changed(Vec<String>),
    Revoked,
}

/// The accepted keys. Copies share one list, so that every connection sees what another one added.
#[derive(Clone, Debug, Default)]
pub struct KnownHosts(Arc<Mutex<Vec<HostKey>>>);

impl KnownHosts {
    pub fn new(keys: Vec<HostKey>) -> Self {
        Self(Arc::new(Mutex::new(keys)))
    }

    fn lock(&self) -> MutexGuard<'_, Vec<HostKey>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn all(&self) -> Vec<HostKey> {
        self.lock().clone()
    }

    fn of(&self, host: &str, port: u16) -> Vec<(bool, PublicKey)> {
        let name = host_name(host, port);
        self.lock().iter().filter(|k| k.host == name).filter_map(|k| Some((k.revoked, k.public()?))).collect()
    }

    /// Whether anything is known about this host, including that a key is revoked.
    pub fn is_listed(&self, host: &str, port: u16) -> bool {
        !self.of(host, port).is_empty()
    }

    pub fn check(&self, host: &str, port: u16, key: &PublicKey) -> Verdict {
        let keys = self.of(host, port);
        let same = |k: &PublicKey| k.key_data() == key.key_data();
        if keys.iter().any(|(revoked, k)| *revoked && same(k)) {
            return Verdict::Revoked;
        }
        let trusted: Vec<_> = keys.iter().filter(|(revoked, _)| !revoked).map(|(_, k)| k).collect();
        if trusted.is_empty() {
            Verdict::Unknown
        } else if trusted.iter().any(|k| same(k)) {
            Verdict::Known
        } else {
            let name = |k: &&PublicKey| format!("{} {}", k.algorithm(), k.fingerprint(HashAlg::Sha256));
            Verdict::Changed(trusted.iter().map(name).collect())
        }
    }

    /// Key types on record. Asking the server for these first lets it prove who it is.
    pub fn algorithms(&self, host: &str, port: u16) -> Vec<Algorithm> {
        self.of(host, port).iter().filter(|(revoked, _)| !revoked).map(|(_, k)| k.algorithm()).collect()
    }

    pub fn add(&self, host: &str, port: u16, key: &PublicKey) {
        self.push(HostKey::new(host, port, key));
    }

    fn push(&self, key: HostKey) {
        let mut all = self.lock();
        if !all.iter().any(|k| (&k.host, &k.key, k.revoked) == (&key.host, &key.key, key.revoked)) {
            all.push(key);
        }
    }

    /// Notes that the server has just proved itself with this key.
    pub fn used(&self, host: &str, port: u16, key: &PublicKey) {
        let this = HostKey::new(host, port, key);
        for k in self.lock().iter_mut().filter(|k| k.host == this.host && k.key == this.key) {
            k.used = Some(this.added);
        }
    }

    /// Forgets a host, but not which keys are revoked.
    pub fn remove(&self, host: &str, port: u16) {
        let name = host_name(host, port);
        self.lock().retain(|k| k.host != name || k.revoked);
    }

    pub fn retain(&self, keep: impl Fn(&HostKey) -> bool) {
        self.lock().retain(keep);
    }

    /// Takes over what OpenSSH knows about a server that nothing is known about yet.
    pub fn take_over(&self, from: &OpenSshFile, host: &str, port: u16) -> io::Result<()> {
        if !self.is_listed(host, port) {
            for (revoked, key) in from.of(host, port)? {
                self.push(HostKey { revoked, ..HostKey::new(host, port, &key) });
            }
        }
        Ok(())
    }
}

/// How a host is written: with its port unless that is 22.
pub fn host_name(host: &str, port: u16) -> String {
    let host = host.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    if port == 22 { host } else { format!("[{host}]:{port}") }
}

/// OpenSSH's `known_hosts`. Never written to.
pub struct OpenSshFile(pub PathBuf);

fn wildcard(pattern: &[u8], text: &[u8]) -> bool {
    match (pattern.first(), text.first()) {
        (None, None) => true,
        (Some(b'*'), _) => {
            wildcard(&pattern[1..], text) || (!text.is_empty() && wildcard(pattern, &text[1..]))
        }
        (Some(b'?'), Some(_)) => wildcard(&pattern[1..], &text[1..]),
        (Some(p), Some(t)) => p.eq_ignore_ascii_case(t) && wildcard(&pattern[1..], &text[1..]),
        _ => false,
    }
}

fn hashed_match(entry: &str, name: &str) -> bool {
    let mut parts = entry.trim_start_matches("|1|").split('|').map(|p| BASE64_STANDARD.decode(p));
    let (Some(Ok(salt)), Some(Ok(hash))) = (parts.next(), parts.next()) else {
        return false;
    };
    Hmac::<Sha1>::new_from_slice(&salt)
        .is_ok_and(|mac| mac.chain_update(name).verify_slice(&hash).is_ok())
}

fn hosts_match(hosts: &str, name: &str) -> bool {
    let mut found = false;
    for entry in hosts.split(',') {
        if entry.starts_with("|1|") {
            found |= hashed_match(entry, name);
        } else if let Some(not) = entry.strip_prefix('!') {
            if wildcard(not.as_bytes(), name.as_bytes()) {
                return false;
            }
        } else {
            found |= wildcard(entry.as_bytes(), name.as_bytes());
        }
    }
    found
}

impl OpenSshFile {
    /// `%USERPROFILE%\.ssh\known_hosts`
    pub fn default_path() -> Self {
        Self(ssh_dir().join("known_hosts"))
    }

    /// The keys of this host, and whether they are revoked.
    fn of(&self, host: &str, port: u16) -> io::Result<Vec<(bool, PublicKey)>> {
        let name = host_name(host, port);
        let text = match fs::read(&self.0) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e),
        };
        let mut found = Vec::new();
        for line in text.lines() {
            let mut fields = line.split_whitespace().peekable();
            let marker = fields.next_if(|f| f.starts_with('@'));
            let (Some(hosts), Some(kind), Some(data)) = (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            if hosts.starts_with('#')
                || !matches!(marker, None | Some("@revoked"))
                || !hosts_match(hosts, &name)
            {
                continue;
            }
            if let Ok(key) = PublicKey::from_openssh(&format!("{kind} {data}")) {
                found.push((marker.is_some(), key));
            }
        }
        Ok(found)
    }
}

pub fn ssh_dir() -> PathBuf {
    std::env::home_dir().unwrap_or_default().join(".ssh")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::{KeyKind, generate};
    use std::process::Command;

    fn key() -> PublicKey {
        PublicKey::from_openssh(&generate(KeyKind::Ed25519, "", None).unwrap().public_line()).unwrap()
    }

    fn line(k: &PublicKey) -> String {
        k.to_openssh().unwrap()
    }

    fn file(text: &str) -> (tempfile::TempDir, OpenSshFile) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("known_hosts");
        fs::write(&path, text).unwrap();
        (dir, OpenSshFile(path))
    }

    fn taken(file: &OpenSshFile, host: &str, port: u16) -> KnownHosts {
        let k = KnownHosts::default();
        k.take_over(file, host, port).unwrap();
        k
    }

    #[test]
    fn learns_and_notices_changes() {
        let k = KnownHosts::default();
        let (a, b) = (key(), key());
        assert_eq!(k.check("Web.Example", 22, &a), Verdict::Unknown);
        k.add("Web.Example", 22, &a);
        k.add("web.example", 22, &a);
        assert_eq!(k.all().len(), 1);
        assert_eq!(k.clone().check("web.example", 22, &a), Verdict::Known);
        assert!(matches!(k.check("web.example", 22, &b), Verdict::Changed(old) if old.len() == 1));
        assert_eq!(k.check("web.example", 2222, &b), Verdict::Unknown);
        k.add("web.example", 2222, &b);
        assert_eq!(k.check("web.example", 2222, &b), Verdict::Known);
        k.remove("WEB.example", 22);
        assert_eq!(k.check("web.example", 22, &b), Verdict::Unknown);
        assert_eq!(k.check("web.example", 2222, &b), Verdict::Known);
    }

    #[test]
    fn another_key_type_also_counts_as_changed() {
        let rsa = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/id_rsa_3072.pub")).unwrap();
        let k = KnownHosts::default();
        k.add("h", 22, &PublicKey::from_openssh(&rsa).unwrap());
        assert!(matches!(k.check("h", 22, &key()), Verdict::Changed(_)));
        assert!(k.algorithms("h", 22)[0].clone().is_rsa());
        assert_eq!(k.all()[0].kind(), "ssh-rsa");
    }

    #[test]
    fn remembers_the_last_use() {
        const DAY: u64 = 24 * 60 * 60;
        let (a, b) = (key(), key());
        let k = KnownHosts::default();
        k.add("h", 22, &a);
        k.add("h", 22, &b);
        k.used("H", 22, &a);
        k.used("other", 22, &b);
        let all = k.all();
        assert!(all[0].used.is_some() && all[1].used.is_none());
        let old = HostKey { added: DAY, used: Some(5 * DAY), ..Default::default() };
        assert_eq!((old.idle_days(9 * DAY), old.idle_days(0)), (4, 0));
        assert_eq!(HostKey { used: None, ..old }.idle_days(9 * DAY), 8);
    }

    #[test]
    fn takes_over_entries_hashed_by_openssh() {
        let (a, b) = (key(), key());
        let (_dir, f) = file(&format!("web.example {}\n[web.example]:2222 {}\n", line(&a), line(&b)));
        let out = Command::new("C:/Windows/System32/OpenSSH/ssh-keygen.exe").arg("-H").arg("-f").arg(&f.0).output().unwrap();
        assert!(out.status.success());
        let hashed = fs::read_to_string(&f.0).unwrap();
        assert!(hashed.starts_with("|1|"));
        assert_eq!(taken(&f, "web.example", 22).check("web.example", 22, &a), Verdict::Known);
        assert_eq!(taken(&f, "web.example", 2222).check("web.example", 2222, &b), Verdict::Known);
        assert!(taken(&f, "elsewhere", 22).all().is_empty());
        assert_eq!(fs::read_to_string(&f.0).unwrap(), hashed);
    }

    #[test]
    fn takes_over_patterns_and_revoked_keys() {
        let (a, b) = (key(), key());
        let (_dir, f) = file(&format!(
            "# comment\n\nbroken line\n*.example,!bad.example {}\n@cert-authority * {}\n@revoked * {}\nz.example ssh-ed25519 notbase64",
            line(&a), line(&b), line(&b)
        ));
        let k = taken(&f, "X.example", 22);
        assert_eq!(k.check("x.example", 22, &a), Verdict::Known);
        assert_eq!(k.check("x.example", 22, &b), Verdict::Revoked);
        // Forgetting the host does not forget that.
        k.remove("x.example", 22);
        assert_eq!(k.check("x.example", 22, &b), Verdict::Revoked);
        assert_eq!(taken(&f, "bad.example", 22).check("bad.example", 22, &a), Verdict::Unknown);
    }

    #[test]
    fn what_is_known_already_stays() {
        let (a, b) = (key(), key());
        let (_dir, f) = file(&format!("h {}", line(&a)));
        let k = KnownHosts::default();
        k.add("h", 22, &b);
        k.take_over(&f, "h", 22).unwrap();
        assert_eq!(k.check("h", 22, &b), Verdict::Known);
        assert_eq!(k.all().len(), 1);
    }

    #[test]
    fn missing_file_is_empty_and_unreadable_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(OpenSshFile(dir.path().join("none")).of("h", 22).unwrap().is_empty());
        // A folder cannot be read as a file.
        assert!(OpenSshFile(dir.path().into()).of("h", 22).is_err());
    }
}

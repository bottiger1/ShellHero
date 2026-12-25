//! OpenSSH's `known_hosts` file: which server keys the user has accepted.

use std::{
    fs,
    io::{self, Write},
    path::PathBuf,
};

use base64::{Engine, prelude::BASE64_STANDARD};
use hmac::{Hmac, KeyInit, Mac};
use russh::keys::{Algorithm, HashAlg, PublicKey};
use sha1::Sha1;

#[derive(Clone, Debug)]
pub struct KnownHosts(pub PathBuf);

#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    Known,
    Unknown,
    /// The host is known, but not with this key. Holds the fingerprints on record.
    Changed(Vec<String>),
    Revoked,
}

struct Entry {
    line: usize,
    revoked: bool,
    key: PublicKey,
}

/// How a host is written in the file.
pub fn host_name(host: &str, port: u16) -> String {
    let host = host.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    if port == 22 { host } else { format!("[{host}]:{port}") }
}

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

impl KnownHosts {
    /// `%USERPROFILE%\.ssh\known_hosts`
    pub fn default_path() -> Self {
        Self(ssh_dir().join("known_hosts"))
    }

    /// A missing file means no known hosts. Any other problem is an error: treating it as
    /// "unknown" would hide a changed key.
    fn text(&self) -> io::Result<String> {
        match fs::read(&self.0) {
            Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
            Err(e) => Err(e),
        }
    }

    fn entries(&self, host: &str, port: u16) -> io::Result<Vec<Entry>> {
        let name = host_name(host, port);
        let mut found = Vec::new();
        for (line, text) in self.text()?.lines().enumerate() {
            let mut fields = text.split_whitespace().peekable();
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
                found.push(Entry { line, revoked: marker.is_some(), key });
            }
        }
        Ok(found)
    }

    /// Whether the file says anything about this host, including that a key is revoked.
    pub fn is_listed(&self, host: &str, port: u16) -> io::Result<bool> {
        Ok(!self.entries(host, port)?.is_empty())
    }

    pub fn check(&self, host: &str, port: u16, key: &PublicKey) -> io::Result<Verdict> {
        let entries = self.entries(host, port)?;
        let same = |e: &&Entry| e.key.key_data() == key.key_data();
        if entries.iter().filter(same).any(|e| e.revoked) {
            return Ok(Verdict::Revoked);
        }
        let mut trusted = entries.iter().filter(|e| !e.revoked).peekable();
        Ok(if trusted.peek().is_none() {
            Verdict::Unknown
        } else if trusted.clone().any(|e| same(&e)) {
            Verdict::Known
        } else {
            Verdict::Changed(
                trusted
                    .map(|e| format!("{} {}", e.key.algorithm(), e.key.fingerprint(HashAlg::Sha256)))
                    .collect(),
            )
        })
    }

    /// Key types on record. Asking the server for these first lets it prove who it is.
    pub fn algorithms(&self, host: &str, port: u16) -> io::Result<Vec<Algorithm>> {
        Ok(self.entries(host, port)?.iter().filter(|e| !e.revoked).map(|e| e.key.algorithm()).collect())
    }

    pub fn add(&self, host: &str, port: u16, key: &PublicKey) -> io::Result<()> {
        let invalid = |e| io::Error::new(io::ErrorKind::InvalidData, e);
        let mut key = key.clone();
        key.set_comment("");
        let line = format!("{} {}\n", host_name(host, port), key.to_openssh().map_err(invalid)?.trim());
        let old = self.text()?;
        if let Some(dir) = self.0.parent() {
            fs::create_dir_all(dir)?;
        }
        let gap = if old.is_empty() || old.ends_with('\n') { "" } else { "\n" };
        let mut file = fs::OpenOptions::new().append(true).create(true).open(&self.0)?;
        file.write_all(format!("{gap}{line}").as_bytes())
    }

    /// Forgets a host, like `ssh-keygen -R`. The previous file is kept as `known_hosts.old`.
    pub fn remove(&self, host: &str, port: u16) -> io::Result<()> {
        let name = host_name(host, port);
        let doomed: Vec<usize> = self.entries(host, port)?.iter().filter(|e| !e.revoked).map(|e| e.line).collect();
        if doomed.is_empty() {
            return Ok(());
        }
        let mut out = String::new();
        for (n, line) in self.text()?.lines().enumerate() {
            if !doomed.contains(&n) {
                out.push_str(line);
                out.push('\n');
                continue;
            }
            // A line can list several hosts. Keep the others.
            let (hosts, rest) = line.trim_start().split_once(char::is_whitespace).unwrap_or((line, ""));
            let others: Vec<&str> = hosts.split(',').filter(|h| !hosts_match(h, &name)).collect();
            if others.iter().any(|h| !h.starts_with('!')) {
                out.push_str(&format!("{} {rest}\n", others.join(",")));
            }
        }
        let with = |suffix: &str| {
            let mut p = self.0.clone().into_os_string();
            p.push(suffix);
            PathBuf::from(p)
        };
        fs::copy(&self.0, with(".old"))?;
        fs::write(with(".new"), out)?;
        fs::rename(with(".new"), &self.0)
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

    fn file(text: &str) -> (tempfile::TempDir, KnownHosts) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("known_hosts");
        fs::write(&path, text).unwrap();
        (dir, KnownHosts(path))
    }

    #[test]
    fn learns_and_notices_changes() {
        let (_dir, k) = file("# comment\n\nbroken line\nother.example ssh-ed25519 notbase64");
        let (a, b) = (key(), key());
        assert_eq!(k.check("Web.Example", 22, &a).unwrap(), Verdict::Unknown);
        k.add("Web.Example", 22, &a).unwrap();
        assert_eq!(k.check("web.example", 22, &a).unwrap(), Verdict::Known);
        assert!(matches!(k.check("web.example", 22, &b).unwrap(), Verdict::Changed(old) if old.len() == 1));
        assert_eq!(k.check("web.example", 2222, &b).unwrap(), Verdict::Unknown);
        k.add("web.example", 2222, &b).unwrap();
        assert_eq!(k.check("web.example", 2222, &b).unwrap(), Verdict::Known);
    }

    #[test]
    fn another_key_type_also_counts_as_changed() {
        let rsa = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/id_rsa_3072.pub")).unwrap();
        let (_dir, k) = file(&format!("h {rsa}"));
        assert!(matches!(k.check("h", 22, &key()).unwrap(), Verdict::Changed(_)));
        assert!(k.algorithms("h", 22).unwrap()[0].clone().is_rsa());
    }

    #[test]
    fn entries_hashed_by_openssh_match() {
        let (_dir, k) = file("");
        let (a, b) = (key(), key());
        k.add("web.example", 22, &a).unwrap();
        k.add("web.example", 2222, &b).unwrap();
        let out = Command::new("C:/Windows/System32/OpenSSH/ssh-keygen.exe").arg("-H").arg("-f").arg(&k.0).output().unwrap();
        assert!(out.status.success());
        assert!(fs::read_to_string(&k.0).unwrap().starts_with("|1|"));
        assert_eq!(k.check("web.example", 22, &a).unwrap(), Verdict::Known);
        assert_eq!(k.check("web.example", 2222, &b).unwrap(), Verdict::Known);
        assert!(matches!(k.check("web.example", 22, &b).unwrap(), Verdict::Changed(_)));
    }

    #[test]
    fn patterns_markers_and_revoked() {
        let (a, b) = (key(), key());
        let line = |k: &PublicKey| k.to_openssh().unwrap();
        let (_dir, k) = file(&format!(
            "*.example,!bad.example {}\n@cert-authority * {}\n@revoked * {}\n",
            line(&a), line(&b), line(&b)
        ));
        assert_eq!(k.check("x.example", 22, &a).unwrap(), Verdict::Known);
        assert_eq!(k.check("bad.example", 22, &a).unwrap(), Verdict::Unknown);
        assert_eq!(k.check("elsewhere", 22, &b).unwrap(), Verdict::Revoked);
    }

    #[test]
    fn remove_keeps_everything_else() {
        let (a, b) = (key(), key());
        let (_dir, k) = file(&format!("# mine\na,b {}\nc {}\n", a.to_openssh().unwrap(), b.to_openssh().unwrap()));
        k.remove("a", 22).unwrap();
        k.remove("c", 22).unwrap();
        assert_eq!(k.check("a", 22, &a).unwrap(), Verdict::Unknown);
        assert_eq!(k.check("b", 22, &a).unwrap(), Verdict::Known);
        assert_eq!(k.check("c", 22, &b).unwrap(), Verdict::Unknown);
        assert!(fs::read_to_string(&k.0).unwrap().starts_with("# mine\n"));
        assert!(k.0.with_extension("old").exists());
    }

    #[test]
    fn unreadable_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        // A folder cannot be read as a file.
        assert!(KnownHosts(dir.path().into()).check("h", 22, &key()).is_err());
    }
}

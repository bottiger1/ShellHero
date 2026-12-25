//! Which key exchange, encryption, integrity and server key methods to offer.

use std::borrow::Cow;

use russh::{Preferred, kex, keys::Algorithm};

use crate::store::PqMode;

/// Each is combined with X25519, so none is weaker than the classical method.
const POST_QUANTUM: [kex::Name; 3] = [
    kex::MLKEM768X25519_SHA256,
    kex::SNTRUP761X25519_SHA512,
    kex::SNTRUP761X25519_SHA512_OPENSSH,
];

const CLASSICAL: [kex::Name; 8] = [
    kex::CURVE25519,
    kex::CURVE25519_PRE_RFC_8731,
    kex::ECDH_SHA2_NISTP256,
    kex::ECDH_SHA2_NISTP384,
    kex::ECDH_SHA2_NISTP521,
    kex::DH_GEX_SHA256,
    kex::DH_G16_SHA512,
    kex::DH_G14_SHA256,
];

const EXTENSIONS: [kex::Name; 2] = [kex::EXTENSION_SUPPORT_AS_CLIENT, kex::EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT];

pub fn is_post_quantum(name: &str) -> bool {
    POST_QUANTUM.iter().any(|n| n.as_ref() == name)
}

/// The names in each group of methods, by what the group is for.
pub(super) fn names(p: &Preferred) -> [(&'static str, Vec<String>); 4] {
    fn list<T: AsRef<str>>(all: &[T]) -> Vec<String> {
        all.iter().map(|n| n.as_ref().to_owned()).collect()
    }
    let mut kex = list(&p.kex);
    kex.retain(|n| !EXTENSIONS.iter().any(|e| e.as_ref() == n));
    let keys = p.key.iter().map(ToString::to_string).collect();
    [("key exchange", kex), ("encryption", list(&p.cipher)), ("integrity check", list(&p.mac)), ("server key", keys)]
}

/// Every method this app can use, by what it is for.
pub fn methods() -> [(&'static str, Vec<String>); 4] {
    names(&preferred(PqMode::Prefer, &[], &[]).expect("nothing is rejected"))
}

/// `known` are key types already on record for the server, which go first. `rejected` are
/// names never to offer. Fails with the group that has nothing left.
pub fn preferred(mode: PqMode, known: &[Algorithm], rejected: &[String]) -> Result<Preferred, &'static str> {
    let allowed = |name: &str| !rejected.iter().any(|r| r == name);
    let mut offer = Vec::new();
    if mode != PqMode::Off {
        offer.extend(POST_QUANTUM);
    }
    if mode != PqMode::Require {
        offer.extend(CLASSICAL);
    }
    offer.retain(|n| allowed(n.as_ref()));
    offer.extend(EXTENSIONS);

    let mut keys = Preferred::DEFAULT.key.into_owned();
    keys.retain(|a| allowed(&a.to_string()));
    let is_known = |a: &Algorithm| {
        let rsa = |a: &Algorithm| matches!(a, Algorithm::Rsa { .. });
        known.iter().any(|k| k == a || (rsa(k) && rsa(a)))
    };
    keys.sort_by_key(|a| !is_known(a));

    let mut cipher = Preferred::DEFAULT.cipher.into_owned();
    cipher.retain(|n| allowed(n.as_ref()));
    let mut mac = Preferred::DEFAULT.mac.into_owned();
    mac.retain(|n| allowed(n.as_ref()));

    let preferred = Preferred {
        kex: Cow::Owned(offer),
        key: Cow::Owned(keys),
        cipher: Cow::Owned(cipher),
        mac: Cow::Owned(mac),
        ..Preferred::DEFAULT
    };
    match names(&preferred).into_iter().find(|(_, names)| names.is_empty()) {
        Some((what, _)) => Err(what),
        None => Ok(preferred),
    }
}

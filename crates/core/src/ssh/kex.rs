//! Which key exchange methods to offer.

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

pub fn is_post_quantum(name: &str) -> bool {
    POST_QUANTUM.iter().any(|n| n.as_ref() == name)
}

/// `known` are key types already on record for the server, which go first.
pub fn preferred(mode: PqMode, known: &[Algorithm]) -> Preferred {
    let mut offer = Vec::new();
    if mode != PqMode::Off {
        offer.extend(POST_QUANTUM);
    }
    if mode != PqMode::Require {
        offer.extend(CLASSICAL);
    }
    offer.extend([
        kex::EXTENSION_SUPPORT_AS_CLIENT,
        kex::EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT,
    ]);

    let mut keys = Preferred::DEFAULT.key.into_owned();
    let is_known = |a: &Algorithm| {
        let rsa = |a: &Algorithm| matches!(a, Algorithm::Rsa { .. });
        known.iter().any(|k| k == a || (rsa(k) && rsa(a)))
    };
    keys.sort_by_key(|a| !is_known(a));
    Preferred { kex: Cow::Owned(offer), key: Cow::Owned(keys), ..Preferred::DEFAULT }
}

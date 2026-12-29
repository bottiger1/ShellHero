//! The master password works through one key for the whole program, so this has a process of its own.

use shellhero_core::{
    keys::{KeyKind, KeyPair, generate, load_private, read_any},
    store::{KeyChoice, MasterError, Proxy, Secret, SecretError, Server, Store, StoredKey},
};

const PASSWORD: &str = "correct horse";

fn text(store: &Store, file: &str) -> String {
    std::fs::read_to_string(store.dir().join(file)).unwrap()
}

#[test]
fn master_password() {
    let dir = tempfile::tempdir().unwrap();
    let secret = |s: &str| Some(Secret::new(s).unwrap());
    let pair = generate(KeyKind::Ed25519, "me@pc", None).unwrap();
    let mut store = Store::open(dir.path()).unwrap();
    let key = StoredKey::new("main", &pair).unwrap();
    let unreadable: Secret = serde_json::from_str("\"AAAA\"").unwrap();
    store.servers = vec![
        Server {
            password: secret("one"),
            key: KeyChoice::Stored(key.id.clone()),
            proxy: Some(Proxy { password: secret("two"), ..Default::default() }),
            ..Default::default()
        },
        Server { password: Some(unreadable.clone()), ..Default::default() },
    ];
    store.keys = vec![key];
    store.settings.default_key_passphrase = secret("three");
    store.settings.server_defaults = Some(Server { key_passphrase: secret("four"), ..Default::default() });
    store.save().unwrap();
    let old = store.servers[0].password.clone().unwrap();
    assert!(!old.needs_master() && !store.is_locked());

    // Every secret changes hands, and no copy is left that only needs Windows.
    let all = |s: &Store| {
        let first = &s.servers[0];
        let defaults = s.settings.server_defaults.as_ref().unwrap();
        let secrets = [&first.password, &first.proxy.as_ref().unwrap().password, &s.settings.default_key_passphrase, &defaults.key_passphrase];
        secrets.map(|s| s.clone().unwrap())
    };
    let plain = |s: &Store| all(s).map(|s| s.reveal().map(|p| p.to_string()).unwrap_or_default());
    let expected = ["one", "two", "three", "four"].map(String::from);
    assert!(matches!(store.set_master("short", true), Err(MasterError::TooShort)));
    assert!(store.master().is_none() && !secret("x").unwrap().needs_master());
    store.set_master(PASSWORD, true).unwrap();
    store.save().unwrap();
    assert!(all(&store).iter().all(Secret::needs_master) && plain(&store) == expected);
    assert!(store.keys[0].secret.as_ref().unwrap().needs_master());
    assert_eq!(store.servers[1].password, Some(unreadable));
    assert_eq!(text(&store, "ShellHero.json"), text(&store, "ShellHero.json.bak"));
    assert!(!text(&store, "ShellHero.json").contains(PASSWORD));
    assert!(matches!(store.set_master("another horse", false), Err(MasterError::AlreadySet)));
    assert!(store.master().unwrap().ask_always && plain(&store) == expected);
    // An open tab may still have the old form.
    assert_eq!(*old.reveal().unwrap(), "one");

    store.servers[0].password = Some(old.clone());
    store.save().unwrap();
    assert!(store.servers[0].password.as_ref().unwrap().needs_master());

    // A wrong password changes nothing. This PC only remembers it when asked to.
    let mut again = Store::open(dir.path()).unwrap();
    assert!(!again.unlock_remembered());
    assert!(matches!(again.unlock("wrong horse"), Err(MasterError::Wrong)));
    again.unlock(PASSWORD).unwrap();
    assert_eq!(plain(&again), expected);
    assert_eq!(again.keys[0].open().unwrap().fingerprint(), pair.fingerprint());
    assert!(matches!(again.set_ask_always("wrong horse", false), Err(MasterError::Wrong)));
    again.set_ask_always(PASSWORD, false).unwrap();
    again.save().unwrap();
    assert!(Store::open(dir.path()).unwrap().unlock_remembered());

    // Changing it keeps the secrets, and the old one no longer works.
    assert!(matches!(again.change_master("wrong horse", "battery staple"), Err(MasterError::Wrong)));
    again.change_master(PASSWORD, "battery staple").unwrap();
    again.save().unwrap();
    let mut other = Store::open(dir.path()).unwrap();
    assert!(other.unlock(PASSWORD).is_err());
    other.unlock("battery staple").unwrap();
    assert_eq!(plain(&other), expected);

    // Exported keys work in OpenSSH's format, with or without a passphrase.
    let path = dir.path().join("exported");
    other.keys[0].open().unwrap().with_passphrase(Some("pass")).unwrap().save_new(&path).unwrap();
    assert!(load_private(&path, None).is_err());
    let back: KeyPair = read_any(&path, Some("pass")).unwrap();
    assert_eq!(back.public_line(), other.keys[0].public);
    assert!(back.public_line().ends_with("me@pc"));

    // Without it everything is Windows' again. What a tab still holds can be read until the end.
    let held = other.servers[0].password.clone().unwrap();
    assert!(matches!(other.remove_master(PASSWORD), Err(MasterError::Wrong)));
    assert!(other.master().is_some() && secret("x").unwrap().needs_master());
    other.remove_master("battery staple").unwrap();
    other.save().unwrap();
    assert!(!all(&other).iter().any(Secret::needs_master) && plain(&other) == expected);
    assert_eq!(*held.reveal().unwrap(), "one");
    assert!(!secret("x").unwrap().needs_master());
    // A form that was open meanwhile brings the old copy back.
    other.servers[0].password = Some(held);
    other.save().unwrap();
    assert!(!other.servers[0].password.as_ref().unwrap().needs_master() && plain(&other) == expected);

    // Older files with secrets are found, others are not.
    let old = tempfile::tempdir().unwrap();
    assert!(other.older_copies(Some(old.path())).is_empty());
    for name in ["servers.json", "settings.json.bak", "themes.json"] {
        std::fs::write(old.path().join(name), "{}").unwrap();
    }
    std::fs::write(dir.path().join("ShellHero.json.damaged"), "{").unwrap();
    assert_eq!(other.older_copies(Some(old.path())).len(), 3);
    assert_eq!(other.older_copies(None).len(), 1);

    // Forgotten: the servers stay, their secrets do not.
    other.set_master(PASSWORD, true).unwrap();
    let locked = other.servers[0].password.clone().unwrap();
    other.give_up_secrets();
    assert!(other.servers.len() == 2 && other.servers[0].password.is_none() && other.keys.is_empty());
    assert!(other.master().is_none());
    // Made with a key that is gone.
    other.set_master(PASSWORD, true).unwrap();
    assert!(matches!(locked.reveal(), Err(SecretError::Reveal)));
}

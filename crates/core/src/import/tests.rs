//! All names, hosts and passwords here are made up.

use russh::keys::{Algorithm, PrivateKey, key::safe_rng};

use super::*;

fn raw(entries: &[(&str, &[(&str, &str)])]) -> RawSessions {
    RawSessions {
        sessions: entries
            .iter()
            .map(|(n, v)| ((*n).into(), v.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect()))
            .collect(),
        host_keys: Vec::new(),
    }
}

fn hide(text: &[u8]) -> String {
    let mut data = text.to_vec();
    data.push(0);
    data.resize(data.len().next_multiple_of(8), 0);
    for block in data.as_chunks_mut::<8>().0 {
        *block = disguise::encode(*block);
    }
    data.resize(data.len().next_multiple_of(3), 0);
    let six = |n: u8| match (n & 0x3f) + b' ' {
        b' ' => 'm',
        b'[' => 'd',
        b'\\' => 'e',
        b']' => 'f',
        b'^' => 'g',
        b'\'' => 'h',
        c => c as char,
    };
    data.chunks(3).flat_map(|c| [six(c[0] >> 2), six(c[0] << 4 | c[1] >> 4), six(c[1] << 2 | c[2] >> 6), six(c[2])]).collect()
}

struct Setup {
    /// Deleted when this goes.
    _dir: tempfile::TempDir,
    store: Store,
}

impl Setup {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("store")).unwrap();
        Self { _dir: dir, store }
    }

    fn import(&mut self, raw: &RawSessions) -> Vec<String> {
        let plan = plan(raw, &self.store);
        apply(plan, &mut self.store, &HashMap::new())
    }

    fn server(&self, name: &str) -> &Server {
        self.store.servers.iter().find(|s| s.name == name).unwrap()
    }
}

fn sample_key(name: &str) -> String {
    format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"))
}

fn sample_ppk(encrypted: bool) -> String {
    let dir = std::fs::read_dir(sample_key("")).unwrap();
    let mut all: Vec<_> = dir.map(|e| e.unwrap().path()).filter(|p| keys::is_ppk(p)).collect();
    all.sort();
    all.into_iter()
        .find(|p| matches!(keys::convert_ppk(p, None, None), Err(KeyError::NeedsPassphrase)) == encrypted)
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

#[test]
fn values_are_inherited_from_folders_and_defaults() {
    let mut t = Setup::new();
    t.import(&raw(&[
        (DEFAULTS, &[("PortNumber", "2200"), ("UserName", "everyone")]),
        ("Work#", &[("PortNumber", "2201"), ("UserName", "worker")]),
        ("Work#EU#", &[("PortNumber", "2202")]),
        ("Work#EU#Lab#", &[]),
        ("Work#EU#Lab#a", &[("HostName", "a.example")]),
        ("Work#EU#Lab#b", &[("HostName", "b.example"), ("PortNumber", "22"), ("UserName", "")]),
        ("Work#c", &[("HostName", "c.example")]),
        ("d", &[("HostName", "root@d.example")]),
        ("Work", &[("HostName", "e.example")]),
    ]));
    let got = |n: &str| {
        let s = t.server(n);
        (s.folder.clone(), s.host.clone(), s.port, s.username.clone())
    };
    let want = |a: &str, b: &str, c, d: &str| (a.to_owned(), b.to_owned(), c, d.to_owned());
    assert_eq!(got("a"), want("Work/EU/Lab", "a.example", 2202, "worker"));
    assert_eq!(got("b"), want("Work/EU/Lab", "b.example", 22, ""));
    assert_eq!(got("c"), want("Work", "c.example", 2201, "worker"));
    assert_eq!(got("d"), want("", "d.example", 2200, "root"));
    assert_eq!(got("Work"), want("", "e.example", 2200, "everyone"), "a server may share a folder's name");
}

#[test]
fn login_steps_become_username_and_password() {
    let long = "a much longer pass phrase with 40+ chars!!";
    let (hidden, umlaut) = (hide(long.as_bytes()), hide("pässwörd".as_bytes()));
    let step = |on: &'static str, secret: &'static str| [("HostName", "h"), ("AutocmdEnable0", "1"), ("Autocmd0", "root "), ("AutocmdEnable1", on), ("AutocmdEncrypted1", "1"), ("Autocmd1", secret)];
    let (hidden, umlaut): (&'static str, &'static str) = (hidden.leak(), umlaut.leak());
    let raw = raw(&[
        ("on", &step("1", hidden)),
        ("off", &step("0", umlaut)),
        ("broken", &step("1", "abcdabcdabcd")),
        ("plain", &[("HostName", "h"), ("AutocmdEnable0", "0"), ("Autocmd0", "unused"), ("AutocmdEnable1", "1"), ("AutocmdHide1", "0"), ("Autocmd1", "open")]),
        ("extra", &[("HostName", "h"), ("AutocmdCount", "4"), ("AutocmdEnable2", "0"), ("Autocmd2", "x"), ("AutocmdEnable3", "1"), ("AutocmdExpect3", "$"), ("Autocmd3", "sudo -i")]),
    ]);
    let mut t = Setup::new();
    let found = plan(&raw, &t.store);
    let get = |n: &str| found.servers.iter().find(|c| c.server.name == n).unwrap();
    let password = |n: &str| get(n).password.as_ref().map(|p| p.reveal().unwrap().to_string());
    assert_eq!((password("on").as_deref(), get("on").import_password), (Some(long), true));
    assert_eq!((password("off").as_deref(), get("off").import_password), (Some("pässwörd"), false));
    assert_eq!((password("broken"), get("broken").notes.len()), (None, 1));
    assert_eq!(password("plain").as_deref(), Some("open"));
    assert_eq!((get("on").server.username.as_str(), get("plain").server.username.as_str()), ("root", ""));
    assert!(get("extra").notes[0].contains("automatic command"));
    assert!(!format!("{found:?}").contains("longer pass"));
    t.import(&raw);
    assert!(t.server("on").password.is_some() && t.server("off").password.is_none());
}

#[test]
fn text_that_is_not_a_hidden_password_is_refused() {
    for text in ["", "abc", "abcd", "ääää", &"m".repeat(12), &"zQ1x".repeat(6)] {
        assert!(decode_hidden(text).is_none(), "{text}");
    }
    // Made by running the algorithm in putty-nd's published `des.c`, apart from this code.
    assert_eq!(*decode_hidden("TG>f=B!2ELM_9(()$25TI@mm").unwrap(), "made up 1");
    assert_eq!(*decode_hidden("X9BF:W=&NFH/#g@*B2!0R?/%ETZ+2B.=5;E@).U+6e8BOU:QG3.Qg2WZHRf(d?H8").unwrap(), "a longer made-up pass phrase, 40+ chars!");
    for n in 1..40 {
        let text = "x".repeat(n);
        assert_eq!(*decode_hidden(&hide(text.as_bytes())).unwrap(), text);
    }
}

#[test]
fn both_tunnel_formats_are_read() {
    let raw = raw(&[(
        "s",
        &[
            ("HostName", "h"),
            ("PortForwardings", r"L8080=web:80,D1080=,L1081=D,4L[::1]\:90=[fe80::1]:91,R2222=127.0.0.1:22,6R*:23=z:24,L70000=a:1,Lx=y"),
            ("PortForwardingsDesc", r"L8080=Web\, main,L1080=Proxy"),
        ],
    )]);
    let store = Setup::new().store;
    let c = plan(&raw, &store).servers.remove(0);
    let got: Vec<_> = c.server.tunnels.iter().map(|t| (t.kind, t.listen_addr.as_str(), t.listen_port, t.target_host.as_str(), t.target_port, t.description.as_str())).collect();
    use TunnelKind::*;
    assert_eq!(got, [
        (Local, "127.0.0.1", 8080, "web", 80, "Web, main"),
        (Socks, "127.0.0.1", 1080, "", 0, "Proxy"),
        (Socks, "127.0.0.1", 1081, "", 0, ""),
        (Local, "::1", 90, "fe80::1", 91, ""),
        (Remote, "localhost", 2222, "127.0.0.1", 22, ""),
        (Remote, "*", 23, "z", 24, ""),
    ]);
    assert_eq!(c.notes.len(), 2, "{:?}", c.notes);
}

#[test]
fn keys_are_stored_once_and_shared() {
    let (shared, locked) = (sample_ppk(false), sample_ppk(true));
    let before = std::fs::read(&shared).unwrap();
    let raw = raw(&[
        (DEFAULTS, &[("PublicKeyFile", &shared)]),
        ("inherits", &[("HostName", "h")]),
        ("none", &[("HostName", "h"), ("PublicKeyFile", "")]),
        ("locked", &[("HostName", "h"), ("PublicKeyFile", &locked)]),
        ("missing", &[("HostName", "h"), ("PublicKeyFile", r"C:\no\such.ppk")]),
    ]);
    let mut t = Setup::new();
    let found = plan(&raw, &t.store);
    assert_eq!(found.locked_keys, [PathBuf::from(&locked)]);
    let secrets = HashMap::from([(PathBuf::from(&locked), Zeroizing::new("123".to_owned()))]);
    let problems = apply(found, &mut t.store, &secrets);
    assert_eq!(problems.len(), 1, "{problems:?}");
    let id = t.store.settings.default_stored_key.clone().unwrap();
    let same = |id: &str, file: &str, passphrase| {
        let key = t.store.key(id).unwrap();
        key.open().unwrap().fingerprint() == keys::read_any(Path::new(file), passphrase).unwrap().fingerprint()
    };
    assert!(same(&id, &shared, None) && t.store.settings.default_key.is_none());
    assert_eq!(t.server("inherits").key, KeyChoice::Default);
    assert_eq!(t.server("none").key, KeyChoice::None);
    assert_eq!(t.server("missing").key, KeyChoice::Path(r"C:\no\such.ppk".into()));
    let KeyChoice::Stored(id) = &t.server("locked").key else { panic!() };
    assert!(same(id, &locked, Some("123")));
    assert_eq!(std::fs::read(&shared).unwrap(), before, "the original is untouched");

    // A second import finds the same keys again.
    let (default, count) = (t.store.settings.default_stored_key.clone(), t.store.keys.len());
    let mut again = plan(&raw, &t.store);
    again.servers.iter_mut().for_each(|c| c.import = true);
    apply(again, &mut t.store, &secrets);
    assert_eq!((t.store.settings.default_stored_key.clone(), t.store.keys.len()), (default, count));
    assert!(t.store.servers.iter().filter(|s| s.name == "inherits").all(|s| s.key == KeyChoice::Default));
}

#[test]
fn an_imported_key_gets_a_free_name() {
    let shared = sample_ppk(false);
    let stem = Path::new(&shared).file_stem().unwrap().to_string_lossy().into_owned();
    let mut t = Setup::new();
    let mine = StoredKey::new(&stem.to_uppercase(), &keys::generate(keys::KeyKind::Ed25519, "", None).unwrap()).unwrap();
    t.store.settings.default_stored_key = Some(mine.id.clone());
    t.store.keys.push(mine.clone());
    t.import(&raw(&[(DEFAULTS, &[("PublicKeyFile", &shared)]), ("s", &[("HostName", "h")])]));
    assert_eq!(t.store.keys[1].name, format!("{stem}-2"));
    assert_eq!(t.store.settings.default_stored_key, Some(mine.id));
    assert_eq!(t.server("s").key, KeyChoice::Stored(t.store.keys[1].id.clone()));
}

#[test]
fn a_default_key_chosen_in_the_app_is_kept() {
    let shared = sample_ppk(false);
    let mut t = Setup::new();
    t.store.settings.default_key = Some("C:/mine".into());
    t.import(&raw(&[(DEFAULTS, &[("PublicKeyFile", &shared)]), ("s", &[("HostName", "h")])]));
    assert_eq!(t.store.settings.default_key, Some("C:/mine".into()));
    assert_eq!(t.server("s").key, KeyChoice::Stored(t.store.keys[0].id.clone()));
}

#[test]
fn colours_and_font_become_the_settings() {
    let mut t = Setup::new();
    t.import(&raw(&[
        (DEFAULTS, &[("Font", "Cascadia Mono"), ("FontHeight", "-16"), ("Colour2", "1,2,3"), ("Colour14", "4,5,6"), ("Colour15", "7,8,9")]),
        ("same", &[("HostName", "h")]),
        ("odd", &[("HostName", "h"), ("Colour0", "9,9,9")]),
    ]));
    let s = &t.store.settings;
    assert_eq!((s.font.as_str(), s.font_size, s.theme.as_str()), ("Cascadia Mono", 12., "From putty-nd"));
    let theme = t.store.theme();
    assert_eq!((theme.background, theme.colors[4], theme.colors[12]), (Rgb(1, 2, 3), Rgb(4, 5, 6), Rgb(7, 8, 9)));
    // One theme for everything, so what a single session changed is left out.
    assert_eq!(t.store.custom_themes.len(), 1);
}

#[test]
fn unchanged_colours_use_the_built_in_theme() {
    let mut t = Setup::new();
    t.import(&raw(&[("s", &[("HostName", "h")])]));
    assert_eq!((t.store.settings.theme.as_str(), t.store.custom_themes.len()), (DEFAULT_THEME, 0));
}

#[test]
fn second_run_leaves_existing_servers_unticked() {
    let raw = raw(&[("F#one", &[("HostName", "h")]), ("one", &[("HostName", "h")])]);
    let mut t = Setup::new();
    let mut first = plan(&raw, &t.store);
    first.servers[1].import = false;
    apply(first, &mut t.store, &HashMap::new());
    let second = plan(&raw, &t.store);
    let ticks: Vec<_> = second.servers.iter().map(|c| (c.server.folder.as_str(), c.exists, c.import)).collect();
    assert_eq!(ticks, [("F", true, false), ("", false, true)]);
}

#[test]
fn notes_shared_by_every_server_are_given_once() {
    let raw = raw(&[
        (DEFAULTS, &[("Cipher", "aes")]),
        ("a", &[("HostName", "h")]),
        ("b", &[("HostName", "h"), ("AgentFwd", "1")]),
    ]);
    let found = plan(&raw, &Setup::new().store);
    let notes: Vec<_> = found.servers.iter().map(|c| c.notes.len()).collect();
    assert_eq!((found.notes.len(), notes), (1, vec![0, 1]));
}

#[test]
fn odd_entries_do_not_stop_the_import() {
    assert_eq!(unescape("a%20b%2Fc%C3%A9%zz%4"), "a b/cé%zz%4");
    let raw = raw(&[
        ("empty", &[]),
        ("old", &[("HostName", "h"), ("Protocol", "telnet")]),
        ("a/b#50% off é", &[("HostName", "[::1]"), ("PortNumber", "99999"), ("ProxyMethod", "2"), ("ProxyHost", "p"), ("ProxyPort", "1080"), ("X11Forward", "1")]),
    ]);
    let mut t = Setup::new();
    let found = plan(&raw, &t.store);
    assert_eq!((found.servers.len(), found.notes.len()), (1, 2));
    assert_eq!(found.servers[0].notes, ["X11 forwarding is not supported."]);
    t.import(&raw);
    let s = t.server("50% off é");
    assert_eq!((s.folder.as_str(), s.host.as_str(), s.port), ("a-b", "::1", 22));
    assert_eq!(s.proxy.as_ref().map(|p| (p.host.as_str(), p.port)), Some(("p", 1080)));
}

/// Writes a key the way PuTTY does.
fn putty_form(key: &PublicKey) -> (String, String) {
    let hex = |b: &[u8]| {
        let text: String = b.iter().map(|b| format!("{b:02x}")).collect();
        format!("0x{}", text.trim_start_matches('0'))
    };
    let blob = key.to_bytes().unwrap();
    let mut parts = Vec::new();
    let mut rest = blob.as_slice();
    while !rest.is_empty() {
        let n = u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
        parts.push(rest[4..4 + n].to_vec());
        rest = &rest[4 + n..];
    }
    match key.algorithm() {
        Algorithm::Ed25519 => {
            let mut y = parts[1].clone();
            let odd = y[31] >> 7;
            y[31] &= 0x7f;
            y.reverse();
            ("ssh-ed25519".into(), format!("0x1{odd},{}", hex(&y)))
        }
        Algorithm::Rsa { .. } => ("rsa2".into(), format!("{},{}", hex(&parts[1]), hex(&parts[2]))),
        a => {
            let (x, y) = parts[2][1..].split_at((parts[2].len() - 1) / 2);
            (a.to_string(), format!("{},{},{}", String::from_utf8_lossy(&parts[1]), hex(x), hex(y)))
        }
    }
}

#[test]
fn trusted_keys_move_over_without_replacing_any() {
    let new = |a| PrivateKey::random(&mut safe_rng(), a).unwrap().public_key().clone();
    let rsa = PublicKey::from_openssh(&keys::generate(keys::KeyKind::Rsa4096, "", None).unwrap().public_line()).unwrap();
    let ec = new(Algorithm::Ecdsa { curve: russh::keys::EcdsaCurve::NistP256 });
    let mut raw = raw(&[
        ("a", &[("HostName", "A.example")]),
        ("b", &[("HostName", "b.example"), ("PortNumber", "2222")]),
        ("skipped", &[("HostName", "c.example")]),
    ]);
    let mut t = Setup::new();
    let known = t.store.known_hosts.clone();
    // Several, because half of all keys have the sign bit set.
    for _ in 0..8 {
        let key = new(Algorithm::Ed25519);
        let (kind, value) = putty_form(&key);
        assert_eq!(host_key(&format!("{kind}@1:h"), &value).unwrap().2.key_data(), key.key_data());
    }
    let ed = new(Algorithm::Ed25519);
    for (key, place) in [(&ed, "22:a.example"), (&rsa, "22:a.example"), (&ec, "2222:b.example"), (&ed, "22:c.example")] {
        let (kind, value) = putty_form(key);
        raw.host_keys.push((format!("{kind}@{place}"), value));
    }
    raw.host_keys.push(("rsa2@22:a.example".into(), "junk".into()));
    raw.host_keys.push(("dss@22:a.example".into(), "0x1,0x2,0x3,0x4".into()));
    let mine = new(Algorithm::Ed25519);
    known.add("b.example", 2222, &mine);
    let mut found = plan(&raw, &t.store);
    found.servers[2].import = false;
    assert!(apply(found, &mut t.store, &HashMap::new()).is_empty());
    assert_eq!(known.all().len(), 3);
    assert_eq!(known.check("a.example", 22, &ed), Verdict::Known);
    use crate::ssh::known_hosts::Verdict;
    assert_eq!(known.check("a.example", 22, &rsa), Verdict::Known);
    assert_eq!(known.check("b.example", 2222, &mine), Verdict::Known);
    assert_eq!(known.check("c.example", 22, &ed), Verdict::Unknown);
}

/// Looks at this PC's real putty-nd settings and prints counts only. Changes nothing.
/// Run by hand: `cargo test -p shellhero-core real_registry -- --ignored --nocapture`
#[test]
#[ignore = "reads this PC's own settings"]
fn real_registry_counts() {
    let Some(raw) = read_registry().unwrap() else { return println!("putty-nd is not used here") };
    let store = Setup::new().store;
    let p = plan(&raw, &store);
    let count = |f: &dyn Fn(&Candidate) -> bool| p.servers.iter().filter(|c| f(c)).count();
    println!("entries {}, servers {}, left out {}", raw.sessions.len(), p.servers.len(), p.notes.len());
    println!("usernames {}", count(&|c| !c.server.username.is_empty()));
    println!("passwords read {}, ticked {}", count(&|c| c.password.is_some()), count(&|c| c.import_password && c.password.is_some()));
    println!("passwords not readable {}", count(&|c| c.notes.iter().any(|n| n.contains("password"))));
    println!("default key {}, other keys {}, locked {}", p.default_key.is_some(), count(&|c| matches!(c.server.key, KeyChoice::Path(_))), p.locked_keys.len());
    println!("with tunnels {}, in folders {}, with notes {}", count(&|c| !c.server.tunnels.is_empty()), count(&|c| !c.server.folder.is_empty()), count(&|c| !c.notes.is_empty()));
    println!("trusted keys {} of {}", p.host_keys.len(), raw.host_keys.len());
    let host = |c: &Candidate| p.host_keys.iter().any(|(h, port, _)| h.eq_ignore_ascii_case(&c.server.host) && *port == c.server.port);
    println!("servers with a trusted key {}", count(&host));
}

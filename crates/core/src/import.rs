//! Brings servers over from putty-nd. The registry is only ever read.

mod disguise;

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
};

use base64::{Engine, prelude::BASE64_STANDARD};
use russh::keys::PublicKey;
use windows::Win32::Globalization::{CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar};
use windows_registry::{CURRENT_USER, Type};
use zeroize::Zeroizing;

use crate::{
    keys::{self, KeyError},
    ssh::known_hosts::KnownHosts,
    store::{DEFAULT_THEME, KeyChoice, Proxy, Secret, Server, Settings, Store, Theme, Tunnel, TunnelKind, built_in},
    term::Rgb,
};

const ROOT: &str = r"Software\SimonTatham\PuTTY";
const DEFAULTS: &str = "Default Settings";

/// Everything read from the registry, as text. Has no `Debug`, because it holds passwords.
#[derive(Default)]
pub struct RawSessions {
    /// By entry name. `#` separates folders, and folders' own entries end in `#`.
    pub sessions: BTreeMap<String, HashMap<String, String>>,
    /// Name (`type@port:host`) and value of each trusted server key.
    pub host_keys: Vec<(String, String)>,
}

/// Text from programs that may use UTF-8 or the PC's own code page.
fn from_local(bytes: &[u8]) -> String {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.into();
    }
    let mut wide = vec![0; bytes.len()];
    let n = unsafe { MultiByteToWideChar(CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, Some(&mut wide)) };
    String::from_utf16_lossy(&wide[..n.max(0) as usize])
}

/// Undoes PuTTY's `%20` style escapes.
fn unescape(name: &str) -> String {
    let bytes = name.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        if bytes[i] == b'%'
            && let Some(&[a, b]) = bytes.get(i + 1..i + 3)
            && let (Some(a), Some(b)) = (hex(a), hex(b))
        {
            out.push((a * 16 + b) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    from_local(&out)
}

/// `None` when putty-nd was never used on this account.
pub fn read_registry() -> std::io::Result<Option<RawSessions>> {
    let text = |value: &windows_registry::Value| match value.ty() {
        Type::U32 => u32::try_from(value.clone()).ok().map(|n| (n as i32).to_string()),
        _ => String::try_from(value.clone()).ok(),
    };
    let open = |key: &str| match CURRENT_USER.open(format!(r"{ROOT}\{key}")).map_err(std::io::Error::from) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        result => result.map(Some),
    };
    let mut raw = RawSessions::default();
    let Some(root) = open("Sessions")? else { return Ok(None) };
    for name in root.keys()? {
        let entry = root.open(&name)?;
        let values = entry.values()?.filter_map(|(k, v)| Some((k, text(&v)?))).collect();
        raw.sessions.insert(unescape(&name), values);
    }
    if let Some(root) = open("SshHostKeys")? {
        raw.host_keys = root.values()?.filter_map(|(k, v)| Some((unescape(&k), text(&v)?))).collect();
    }
    Ok((!raw.sessions.is_empty()).then_some(raw))
}

/// One entry's settings with everything it inherits.
struct Resolved<'a>(Vec<&'a HashMap<String, String>>);

impl<'a> Resolved<'a> {
    fn new(raw: &'a RawSessions, name: &str) -> Self {
        let mut chain = vec![name.to_owned()];
        let mut rest = name.trim_end_matches('#');
        while let Some((parents, _)) = rest.rsplit_once('#') {
            chain.push(format!("{parents}#"));
            rest = parents;
        }
        chain.push(DEFAULTS.into());
        chain.dedup();
        Self(chain.iter().filter_map(|n| raw.sessions.get(n)).collect())
    }

    /// An empty value that is present wins over an inherited one.
    fn get(&self, key: &str) -> Option<&'a str> {
        self.0.iter().find_map(|v| v.get(key)).map(String::as_str)
    }

    fn text(&self, key: &str) -> &'a str {
        self.get(key).unwrap_or_default().trim()
    }

    fn number(&self, key: &str, default: i32) -> i32 {
        self.get(key).and_then(|v| v.trim().parse().ok()).unwrap_or(default)
    }
}

/// putty-nd hides passwords with a key fixed in the program, so this only undoes a disguise. `None` when the text does not decode cleanly, as a newer build's might not.
fn decode_hidden(text: &str) -> Option<Zeroizing<String>> {
    if text.is_empty() || !text.len().is_multiple_of(4) || !text.is_ascii() {
        return None;
    }
    let six = |c: u8| {
        let c = match c {
            b'm' => b' ',
            b'd' => b'[',
            b'e' => b'\\',
            b'f' => b']',
            b'g' => b'^',
            b'h' => b'\'',
            c => c,
        };
        c.wrapping_sub(b' ') & 0x3f
    };
    let mut data = Zeroizing::new(Vec::new());
    for c in text.as_bytes().chunks_exact(4) {
        let [a, b, c, d] = [six(c[0]), six(c[1]), six(c[2]), six(c[3])];
        data.extend([a << 2 | b >> 4, b << 4 | c >> 2, c << 6 | d]);
    }
    let whole = data.len() / 8 * 8;
    data.truncate(whole);
    for block in data.as_chunks_mut::<8>().0 {
        *block = disguise::decode(*block);
    }
    // The text ends in the last block and only zeros follow it. Garbage hardly ever does that.
    let end = data.iter().position(|b| *b == 0)?;
    let clean = end > 0 && end + 8 >= data.len() && data[end..].iter().all(|b| *b == 0);
    let text = Zeroizing::new(from_local(&data[..end]));
    (clean && !text.chars().any(char::is_control)).then_some(text)
}

/// Splits PuTTY's `name=value,name=value` lists.
fn pairs(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let (mut name, mut value, mut in_value) = (String::new(), String::new(), false);
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            ',' => {
                out.push((std::mem::take(&mut name), std::mem::take(&mut value)));
                in_value = false;
                continue;
            }
            '=' if !in_value => {
                in_value = true;
                continue;
            }
            _ => {}
        }
        let c = if c == '\\' { chars.next().unwrap_or(c) } else { c };
        if in_value { value.push(c) } else { name.push(c) }
    }
    out.push((name, value));
    out.retain(|(name, _)| !name.is_empty());
    out
}

fn tunnel(name: &str, value: &str, everyone: [bool; 2]) -> Option<Tunnel> {
    let mut rest = name.trim_start_matches(['4', '6']).chars();
    let kind = match rest.next()? {
        'D' => TunnelKind::Socks,
        'L' if value == "D" => TunnelKind::Socks,
        'L' => TunnelKind::Local,
        'R' => TunnelKind::Remote,
        _ => return None,
    };
    let split = |text: &str| -> Option<(String, u16)> {
        let (host, port) = text.rsplit_once(':').unwrap_or(("", text));
        let port = port.trim().parse().ok().filter(|p| *p != 0)?;
        Some((host.trim_matches(['[', ']']).to_owned(), port))
    };
    let (listen_addr, listen_port) = split(rest.as_str())?;
    let (target_host, target_port) = match kind {
        TunnelKind::Socks => (String::new(), 0),
        _ => split(value).filter(|t| !t.0.is_empty())?,
    };
    let everyone = everyone[usize::from(kind == TunnelKind::Remote)];
    let listen_addr = match (listen_addr.is_empty(), everyone, kind) {
        (false, ..) => listen_addr,
        (_, true, _) => "*".into(),
        (_, _, TunnelKind::Remote) => "localhost".into(),
        _ => "127.0.0.1".into(),
    };
    Some(Tunnel { kind, listen_addr, listen_port, target_host, target_port, ..Default::default() })
}

fn tunnels(s: &Resolved, problems: &mut Vec<String>) -> Vec<Tunnel> {
    let everyone = [s.number("LocalPortAcceptAll", 0) != 0, s.number("RemotePortAcceptAll", 0) != 0];
    // SOCKS tunnels are listed under D in one place and may be under L in the other.
    let plain = |name: &str| name.replacen('D', "L", 1);
    let notes = pairs(s.text("PortForwardingsDesc"));
    let mut out = Vec::new();
    for (name, value) in pairs(s.text("PortForwardings")) {
        match tunnel(&name, &value, everyone) {
            Some(mut t) => {
                if let Some((_, note)) = notes.iter().find(|(n, _)| plain(n) == plain(&name)) {
                    t.description = note.clone();
                }
                out.push(t);
            }
            None => problems.push(format!("The tunnel {name} could not be read.")),
        }
    }
    out
}

fn theme(s: &Resolved) -> Theme {
    let base = built_in().swap_remove(0);
    let color = |i: usize, default: Rgb| {
        let mut parts = s.text(&format!("Colour{i}")).split(',').map(|p| p.trim().parse().ok());
        match [parts.next(), parts.next(), parts.next()] {
            [Some(Some(r)), Some(Some(g)), Some(Some(b))] => Rgb(r, g, b),
            _ => default,
        }
    };
    Theme {
        name: String::new(),
        foreground: color(0, base.foreground),
        background: color(2, base.background),
        cursor: color(5, base.cursor),
        selection: base.selection,
        // Each colour is followed by its bold version.
        colors: std::array::from_fn(|i| color(6 + i % 8 * 2 + i / 8, base.colors[i])),
        bold_is_bright: s.number("BoldAsColour", 1) != 0,
    }
}

fn same_colors(a: &Theme, b: &Theme) -> bool {
    Theme { name: String::new(), ..a.clone() } == Theme { name: String::new(), ..b.clone() }
}

/// One server found in putty-nd.
#[derive(Clone, Debug)]
pub struct Candidate {
    /// `key` still points to the original file.
    pub server: Server,
    pub password: Option<Secret>,
    /// Ticked for import.
    pub import: bool,
    pub import_password: bool,
    /// A server with this name is already in the same folder.
    pub exists: bool,
    /// What will be missing afterwards.
    pub notes: Vec<String>,
    theme: Theme,
}

#[derive(Clone, Debug)]
pub struct ImportPlan {
    pub servers: Vec<Candidate>,
    pub default_key: Option<PathBuf>,
    pub font: Option<String>,
    pub font_size: Option<f32>,
    /// Keys that need their passphrase before they can be converted.
    pub locked_keys: Vec<PathBuf>,
    /// Entries that cannot be imported, and why.
    pub notes: Vec<String>,
    theme: Theme,
    host_keys: Vec<(String, u16, PublicKey)>,
}

fn key_path(s: &Resolved) -> Option<PathBuf> {
    let path = s.text("PublicKeyFile").trim_matches('"');
    (!path.is_empty()).then(|| path.into())
}

/// Works out what an import would do. Changes nothing.
pub fn plan(raw: &RawSessions, store: &Store) -> ImportPlan {
    let defaults = Resolved::new(raw, DEFAULTS);
    let default_key = key_path(&defaults);
    let mut out = ImportPlan {
        servers: Vec::new(),
        default_key: default_key.clone(),
        font: Some(defaults.text("Font")).filter(|f| !f.is_empty()).or(defaults.get("FontName")).map(str::to_owned).filter(|f| !f.is_empty()),
        font_size: match defaults.number("FontHeight", 0) {
            0 => None,
            // Negative sizes are in pixels.
            n if n < 0 => Some(n.unsigned_abs() as f32 * 0.75),
            n => Some(n as f32),
        }
        .filter(|n| (4.0..=72.).contains(n)),
        locked_keys: Vec::new(),
        notes: unsupported(&defaults).into_iter().map(|n| format!("All servers: {n}")).collect(),
        theme: theme(&defaults),
        host_keys: raw.host_keys.iter().filter_map(|(k, v)| host_key(k, v)).collect(),
    };
    for name in raw.sessions.keys().filter(|n| *n != DEFAULTS && !n.ends_with('#')) {
        let s = Resolved::new(raw, name);
        let shown = name.replace('#', " / ");
        if s.text("HostName").is_empty() {
            out.notes.push(format!("{shown}: has no address, so it was left out."));
            continue;
        }
        let protocol = s.get("Protocol").unwrap_or("ssh");
        if protocol != "ssh" {
            out.notes.push(format!("{shown}: uses {protocol} instead of SSH, so it was left out."));
            continue;
        }
        out.servers.push(candidate(name, &s, &defaults, store));
    }
    let used = out.servers.iter().filter_map(|c| match &c.server.key {
        KeyChoice::Path(p) => Some(p),
        _ => None,
    });
    let mut keys: Vec<&PathBuf> = used.chain(&default_key).collect();
    keys.sort();
    keys.dedup();
    for key in keys {
        if keys::is_ppk(key) && matches!(keys::convert_ppk(key, None, None), Err(KeyError::NeedsPassphrase)) {
            out.locked_keys.push(key.clone());
        }
    }
    out
}

/// Settings this app does not have.
fn unsupported(s: &Resolved) -> Vec<String> {
    let mut notes = Vec::new();
    for (key, what) in [("X11Forward", "X11 forwarding"), ("AgentFwd", "Agent forwarding"), ("LogType", "Logging to a file")] {
        if s.number(key, 0) != 0 {
            notes.push(format!("{what} is not supported."));
        }
    }
    if !s.text("RemoteCommand").is_empty() {
        notes.push("The remote command is not imported.".into());
    }
    if s.get("Cipher").or(s.get("KEX")).is_some() {
        notes.push("The order of encryption methods is not imported.".into());
    }
    notes
}

fn candidate(name: &str, s: &Resolved, defaults: &Resolved, store: &Store) -> Candidate {
    let mut notes = Vec::new();
    let (folder, name) = name.rsplit_once('#').unwrap_or(("", name));
    let folder = folder.split('#').filter(|f| !f.is_empty()).map(|f| f.replace('/', "-")).collect::<Vec<_>>().join("/");

    let mut username = String::new();
    let (mut password, mut import_password) = (None, false);
    for i in 0..s.number("AutocmdCount", 2).clamp(0, 32) {
        let field = |what: &str| format!("Autocmd{what}{i}");
        let on = s.number(&field("Enable"), if i > 1 { -1 } else { 0 });
        if on < 0 {
            break;
        }
        let expect = s.get(&field("Expect")).unwrap_or(["ogin: ", "assword: "].get(i as usize).unwrap_or(&""));
        let value = s.get(&field("")).unwrap_or_default();
        let hidden = s.number(&field("Hide"), i32::from(i == 1)) != 0 && s.number(&field("Encrypted"), 0) != 0;
        let expect = expect.to_lowercase();
        if value.is_empty() {
        } else if expect.contains("assword") && password.is_none() {
            let plain = if hidden { decode_hidden(value) } else { Some(Zeroizing::new(value.to_owned())) };
            match plain.map(|p| Secret::new(&p)) {
                Some(Ok(secret)) => (password, import_password) = (Some(secret), on != 0),
                _ => notes.push("The saved password could not be read.".into()),
            }
        } else if expect.contains("ogin") && username.is_empty() {
            if on != 0 && !hidden {
                username = value.trim().into();
            }
        } else if on != 0 {
            notes.push("An automatic command after login is not imported.".into());
        }
    }
    let mut host = s.text("HostName");
    if let Some((user, rest)) = host.rsplit_once('@') {
        if username.is_empty() {
            username = user.into();
        }
        host = rest;
    }
    if username.is_empty() {
        username = s.text("UserName").into();
    }

    let key = match key_path(s) {
        k if k == key_path(defaults) => KeyChoice::Default,
        None => KeyChoice::None,
        Some(path) => {
            if !path.exists() {
                notes.push(format!("The key file {} does not exist.", path.display()));
            }
            KeyChoice::Path(path)
        }
    };
    let proxy = match s.number("ProxyMethod", 0) {
        2 => Some(Proxy {
            host: s.text("ProxyHost").into(),
            port: s.number("ProxyPort", 80).try_into().unwrap_or(1080),
            username: s.text("ProxyUsername").into(),
            password: s.get("ProxyPassword").filter(|p| !p.is_empty()).and_then(|p| Secret::new(p).ok()),
        }),
        0 => None,
        _ => {
            notes.push("Its proxy is not SOCKS5, so it is not imported.".into());
            None
        }
    };
    // Said once for all servers when it comes from the shared defaults.
    let shared = unsupported(defaults);
    notes.extend(unsupported(s).into_iter().filter(|n| !shared.contains(n)));

    let tunnels = tunnels(s, &mut notes);
    let exists = store.servers.iter().any(|o| {
        o.name.eq_ignore_ascii_case(name) && o.folder.eq_ignore_ascii_case(&folder)
    });
    Candidate {
        server: Server {
            name: name.into(),
            folder,
            host: host.trim_matches(['[', ']']).into(),
            port: s.number("PortNumber", 22).try_into().ok().filter(|p| *p != 0).unwrap_or(22),
            username,
            key,
            tunnels,
            proxy,
            ..Default::default()
        },
        password,
        import: !exists,
        import_password,
        exists,
        notes,
        theme: theme(s),
    }
}

/// Turns one of PuTTY's trusted keys into OpenSSH's form.
fn host_key(name: &str, value: &str) -> Option<(String, u16, PublicKey)> {
    let (kind, place) = name.split_once('@')?;
    let (port, host) = place.split_once(':')?;
    let number = |text: &str| -> Option<Vec<u8>> {
        let digits = text.trim().strip_prefix("0x")?;
        let digits = format!("{}{digits}", if digits.len() % 2 == 1 { "0" } else { "" });
        let bytes = digits.as_bytes().chunks(2).map(|c| u8::from_str_radix(std::str::from_utf8(c).ok()?, 16).ok());
        let bytes: Vec<u8> = bytes.collect::<Option<_>>()?;
        Some(bytes.into_iter().skip_while(|b| *b == 0).collect())
    };
    let padded = |n: Vec<u8>, size: usize| -> Option<Vec<u8>> {
        let mut out = vec![0; size.checked_sub(n.len())?];
        out.extend(n);
        Some(out)
    };
    let mut blob = Vec::new();
    let mut put = |data: &[u8]| {
        blob.extend((data.len() as u32).to_be_bytes());
        blob.extend(data);
    };
    let kind = if kind == "rsa2" { "ssh-rsa" } else { kind };
    put(kind.as_bytes());
    let parts: Vec<&str> = value.split(',').collect();
    match (kind, parts.as_slice()) {
        ("ssh-rsa", [e, n]) => {
            for part in [e, n] {
                let mut n = number(part)?;
                if n.first().is_some_and(|b| b & 0x80 != 0) {
                    n.insert(0, 0);
                }
                put(&n);
            }
        }
        ("ssh-ed25519", [x, y]) => {
            let mut key = padded(number(y)?, 32)?;
            key.reverse();
            key[31] |= (number(x)?.last().copied().unwrap_or(0) & 1) << 7;
            put(&key);
        }
        (_, [curve, x, y]) if kind.strip_prefix("ecdsa-sha2-") == Some(curve) => {
            let size = match *curve {
                "nistp256" => 32,
                "nistp384" => 48,
                "nistp521" => 66,
                _ => return None,
            };
            put(curve.as_bytes());
            put(&[vec![4], padded(number(x)?, size)?, padded(number(y)?, size)?].concat());
        }
        _ => return None,
    }
    let key = PublicKey::from_openssh(&format!("{kind} {}", BASE64_STANDARD.encode(blob))).ok()?;
    Some((host.trim_matches(['[', ']']).into(), port.parse().ok()?, key))
}

/// Where imported keys and trusted servers go.
pub struct Places {
    pub keys: PathBuf,
    pub known_hosts: KnownHosts,
}

/// Converts a key once, or finds the copy an earlier import made.
fn convert(path: &Path, passphrase: Option<&str>, dir: &Path) -> Result<PathBuf, KeyError> {
    if !keys::is_ppk(path) {
        // Already in OpenSSH's format, or unreadable, which this reports.
        return keys::inspect(path, None).map(|_| path.into());
    }
    let pair = keys::convert_ppk(path, passphrase, passphrase)?;
    let stem = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let mut n = 1;
    loop {
        let to = dir.join(if n == 1 { stem.clone() } else { format!("{stem}-{n}") });
        match pair.save_new(&to) {
            Ok(()) => return Ok(to),
            Err(KeyError::Exists(_)) => {
                if keys::inspect(&to, None).is_ok_and(|old| old.fingerprint() == pair.fingerprint()) {
                    return Ok(to);
                }
                n += 1;
            }
            Err(e) => return Err(e),
        }
    }
}

/// Finds a theme with these colours or adds one. Returns its name.
fn adopt(theme: &Theme, name: &str, store: &mut Store) -> String {
    let all = store.themes();
    if let Some(found) = all.iter().find(|t| same_colors(t, theme)) {
        return found.name.clone();
    }
    let taken = |name: &str| all.iter().any(|t| t.name == name);
    let name = std::iter::once(name.to_owned())
        .chain((2..).map(|n| format!("{name} {n}")))
        .find(|n| !taken(n))
        .unwrap_or_default();
    store.custom_themes.push(Theme { name: name.clone(), ..theme.clone() });
    name
}

/// Adds the ticked servers to `store`, which the caller then saves. Returns what went wrong.
/// None of it stops the rest.
pub fn apply(
    plan: ImportPlan,
    store: &mut Store,
    passphrases: &HashMap<PathBuf, Zeroizing<String>>,
    places: &Places,
) -> Vec<String> {
    let mut problems = Vec::new();
    let chosen: Vec<Candidate> = plan.servers.into_iter().filter(|c| c.import).collect();
    if chosen.is_empty() {
        return problems;
    }

    let mut converted: HashMap<PathBuf, Option<PathBuf>> = HashMap::new();
    let mut key = |path: &Path| {
        let result = converted.entry(path.into()).or_insert_with(|| {
            let passphrase = passphrases.get(path).map(|p| p.as_str());
            convert(path, passphrase, &places.keys)
                .map_err(|e| problems.push(format!("The key {} was not imported: {e}.", path.display())))
                .ok()
        });
        result.clone()
    };

    // Global settings only move over while they are untouched.
    let fresh = Settings::default();
    let settings = &mut store.settings;
    let default_key = plan.default_key.as_deref().and_then(&mut key);
    if settings.default_key.is_none() {
        settings.default_key = default_key.clone();
    }
    if settings.font == fresh.font && settings.font_size == fresh.font_size {
        settings.font = plan.font.unwrap_or(fresh.font);
        settings.font_size = plan.font_size.unwrap_or(fresh.font_size);
    }
    let shared = adopt(&plan.theme, "From putty-nd", store);
    if store.settings.theme == DEFAULT_THEME {
        store.settings.theme = shared;
    }

    for mut c in chosen {
        c.server.key = match c.server.key {
            KeyChoice::Default if default_key != store.settings.default_key => {
                match default_key.clone().or(plan.default_key.clone()) {
                    Some(path) => KeyChoice::Path(path),
                    None => KeyChoice::None,
                }
            }
            // A key that could not be converted stays visible, so it can be fixed later.
            KeyChoice::Path(path) => KeyChoice::Path(key(&path).unwrap_or(path)),
            other => other,
        };
        let theme = adopt(&c.theme, &format!("From putty-nd: {}", c.server.name), store);
        c.server.theme = (theme != store.settings.theme).then_some(theme);
        if c.import_password {
            c.server.password = c.password;
        }
        store.servers.push(c.server);
    }

    // Never adds to a server that is already known, so nothing gets replaced or doubted.
    let mut places_done = Vec::new();
    for s in &store.servers {
        let place = (s.host.to_ascii_lowercase(), s.port);
        if places_done.contains(&place) {
            continue;
        }
        let keys: Vec<_> = plan.host_keys.iter().filter(|(h, p, _)| h.eq_ignore_ascii_case(&s.host) && *p == s.port).collect();
        if keys.is_empty() {
            continue;
        }
        let known = &places.known_hosts;
        let result = known.is_listed(&s.host, s.port).and_then(|listed| {
            if !listed {
                for (_, _, key) in keys {
                    known.add(&s.host, s.port, key)?;
                }
            }
            Ok(())
        });
        if let Err(e) = result {
            problems.push(format!("Trusted server keys were not imported: {e}."));
            break;
        }
        places_done.push(place);
    }
    problems
}

#[cfg(test)]
mod tests;

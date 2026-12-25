//! Saved servers, settings and themes, kept as JSON in one folder.

mod secret;
mod theme;

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value};

pub use secret::{Secret, SecretError};
pub use theme::{DEFAULT_THEME, Theme, built_in};

use crate::pacer::Limits;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PqMode {
    /// Post-quantum first, classical when the server has nothing better.
    #[default]
    Prefer,
    Require,
    Off,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyChoice {
    #[default]
    Default,
    Path(PathBuf),
    None,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TunnelKind {
    #[default]
    Local,
    Remote,
    Socks,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tunnel {
    pub kind: TunnelKind,
    pub listen_addr: String,
    pub listen_port: u16,
    pub target_host: String,
    pub target_port: u16,
    pub description: String,
    pub auto_start: bool,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for Tunnel {
    fn default() -> Self {
        Self {
            kind: TunnelKind::Local,
            listen_addr: "127.0.0.1".into(),
            listen_port: 0,
            target_host: String::new(),
            target_port: 0,
            description: String::new(),
            auto_start: true,
            extra: Map::new(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Proxy {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: Option<Secret>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Server {
    pub id: String,
    pub name: String,
    /// Nested folders are separated by `/`. Empty means the top level.
    pub folder: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: Option<Secret>,
    pub key: KeyChoice,
    pub key_passphrase: Option<Secret>,
    pub tunnels: Vec<Tunnel>,
    pub proxy: Option<Proxy>,
    /// `None` uses the global setting.
    pub post_quantum: Option<PqMode>,
    pub theme: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for Server {
    fn default() -> Self {
        Self {
            id: new_id(),
            name: String::new(),
            folder: String::new(),
            host: String::new(),
            port: 22,
            username: String::new(),
            password: None,
            key: KeyChoice::Default,
            key_passphrase: None,
            tunnels: Vec::new(),
            proxy: None,
            post_quantum: None,
            theme: None,
            extra: Map::new(),
        }
    }
}

/// An id that is unique among this user's servers. It is not a secret.
pub fn new_id() -> String {
    use std::hash::{BuildHasher, RandomState};
    format!("{:016x}", RandomState::new().hash_one(std::time::Instant::now()))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Drawing {
    #[default]
    Automatic,
    Cpu,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub default_key: Option<PathBuf>,
    pub default_key_passphrase: Option<Secret>,
    pub post_quantum: PqMode,
    pub theme: String,
    pub font: String,
    pub font_size: f32,
    pub scrollback: usize,
    /// Zero turns keepalives off.
    pub keepalive_seconds: u32,
    pub drawing: Drawing,
    pub frame_limits: Limits,
    pub import_offered: bool,
    pub sidebar_hidden: bool,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            default_key: None,
            default_key_passphrase: None,
            post_quantum: PqMode::Prefer,
            theme: DEFAULT_THEME.into(),
            font: "Consolas".into(),
            font_size: 11.,
            scrollback: 10_000,
            keepalive_seconds: 30,
            drawing: Drawing::Automatic,
            frame_limits: Limits::default(),
            import_offered: false,
            sidebar_hidden: false,
            extra: Map::new(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct ServerFile {
    folders: Vec<String>,
    servers: Vec<Server>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct ThemeFile {
    themes: Vec<Theme>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("{} is damaged and was left as it is: {detail}", file.display())]
    Damaged {
        file: PathBuf,
        /// The copy kept from the previous save, if there is one that can be read.
        backup: Option<PathBuf>,
        detail: String,
    },
    #[error("cannot use {}: {source}", file.display())]
    Io { file: PathBuf, source: std::io::Error },
}

pub struct Store {
    dir: PathBuf,
    pub settings: Settings,
    pub servers: Vec<Server>,
    /// Folders, including empty ones. Folders that hold servers may be missing here.
    pub folders: Vec<String>,
    /// The user's own themes. See [`Store::themes`] for all of them.
    pub custom_themes: Vec<Theme>,
    server_extra: Map<String, Value>,
    theme_extra: Map<String, Value>,
    saved: [Option<String>; 3],
}

impl std::fmt::Debug for Store {
    // Leaves out `saved`, which holds the files as written.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("settings", &self.settings)
            .field("servers", &self.servers)
            .finish_non_exhaustive()
    }
}

const FILES: [&str; 3] = ["settings.json", "servers.json", "themes.json"];

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

fn load<T: DeserializeOwned + Default>(file: &Path) -> Result<(T, Option<String>), StoreError> {
    let io = |source| StoreError::Io { file: file.into(), source };
    let backup = with_suffix(file, ".bak");
    let usable = |path: &Path| {
        fs::read_to_string(path).is_ok_and(|text| serde_json::from_str::<T>(&text).is_ok())
    };
    let damaged = |detail: String| StoreError::Damaged {
        file: file.into(),
        backup: usable(&backup).then(|| backup.clone()),
        detail,
    };
    let bytes = match fs::read(file) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return if usable(&backup) {
                Err(damaged("the file is missing".into()))
            } else {
                Ok((T::default(), None))
            };
        }
        Err(e) => return Err(io(e)),
    };
    let text = String::from_utf8(bytes).map_err(|_| damaged("it is not text".into()))?;
    match serde_json::from_str(&text) {
        Ok(value) => Ok((value, Some(text))),
        // Only the position: serde's message can quote the file's contents.
        Err(e) => Err(damaged(format!("line {}, column {}", e.line(), e.column()))),
    }
}

/// Writes through a temporary file so a crash never leaves half a file.
fn replace(file: &Path, text: &str) -> std::io::Result<()> {
    let tmp = with_suffix(file, ".tmp");
    let mut out = fs::File::create(&tmp)?;
    out.write_all(text.as_bytes())?;
    out.sync_all()?;
    drop(out);
    fs::rename(&tmp, file)
}

impl Store {
    /// `%APPDATA%\SshTabs`
    pub fn default_dir() -> PathBuf {
        std::env::var_os("APPDATA").map_or_else(|| ".".into(), PathBuf::from).join("SshTabs")
    }

    pub fn open(dir: &Path) -> Result<Self, StoreError> {
        let (settings, s0) = load::<Settings>(&dir.join(FILES[0]))?;
        let (servers, s1) = load::<ServerFile>(&dir.join(FILES[1]))?;
        let (themes, s2) = load::<ThemeFile>(&dir.join(FILES[2]))?;
        Ok(Self {
            dir: dir.into(),
            settings,
            servers: servers.servers,
            folders: servers.folders,
            custom_themes: themes.themes,
            server_extra: servers.extra,
            theme_extra: themes.extra,
            saved: [s0, s1, s2],
        })
    }

    /// Puts the previous copy back. The damaged file is kept with `.damaged` added.
    pub fn restore_backup(file: &Path) -> Result<(), StoreError> {
        let io = |source| StoreError::Io { file: file.into(), source };
        if file.exists() {
            fs::rename(file, with_suffix(file, ".damaged")).map_err(io)?;
        }
        fs::copy(with_suffix(file, ".bak"), file).map_err(io)?;
        Ok(())
    }

    /// Writes whatever changed, keeping one previous copy of each file.
    pub fn save(&mut self) -> Result<(), StoreError> {
        let texts = [
            serde_json::to_string_pretty(&self.settings),
            serde_json::to_string_pretty(&ServerFile {
                folders: self.folders.clone(),
                servers: self.servers.clone(),
                extra: self.server_extra.clone(),
            }),
            serde_json::to_string_pretty(&ThemeFile {
                themes: self.custom_themes.clone(),
                extra: self.theme_extra.clone(),
            }),
        ];
        for ((name, text), saved) in FILES.iter().zip(texts).zip(&mut self.saved) {
            let text = text.expect("settings always convert to JSON");
            if saved.as_ref() == Some(&text) {
                continue;
            }
            let file = self.dir.join(name);
            let io = |source| StoreError::Io { file: file.clone(), source };
            fs::create_dir_all(&self.dir).map_err(io)?;
            if let Some(previous) = saved.as_ref() {
                replace(&with_suffix(&file, ".bak"), previous).map_err(io)?;
            }
            replace(&file, &text).map_err(io)?;
            *saved = Some(text);
        }
        Ok(())
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Every theme, built-in ones first.
    pub fn themes(&self) -> Vec<Theme> {
        built_in().into_iter().chain(self.custom_themes.iter().cloned()).collect()
    }

    /// The theme a server uses. Falls back when a theme was deleted.
    pub fn theme_for(&self, server: &Server) -> Theme {
        let themes = self.themes();
        let find = |name: &str| themes.iter().find(|t| t.name == name).cloned();
        server
            .theme
            .as_deref()
            .and_then(find)
            .or_else(|| find(&self.settings.theme))
            .unwrap_or_else(|| themes[0].clone())
    }

    pub fn server(&self, id: &str) -> Option<&Server> {
        self.servers.iter().find(|s| s.id == id)
    }

    /// Adds the server, or replaces the one with the same id.
    pub fn put_server(&mut self, server: Server) {
        match self.servers.iter_mut().find(|s| s.id == server.id) {
            Some(old) => *old = server,
            None => self.servers.push(server),
        }
    }

    /// Saves a password that just worked for `user` on `used`, with the username if there was none.
    /// Returns false if the server is gone or now leads somewhere else.
    pub fn save_password(&mut self, used: &Server, user: &str, password: Secret) -> bool {
        let Some(s) = self.servers.iter_mut().find(|s| s.id == used.id) else { return false };
        let same_user = s.username.is_empty() || s.username == user;
        if s.host != used.host || s.port != used.port || !same_user {
            return false;
        }
        s.username = user.to_owned();
        s.password = Some(password);
        true
    }

    /// Every folder, including parents and those only named by a server, sorted.
    pub fn all_folders(&self) -> Vec<String> {
        let mut all = std::collections::BTreeSet::new();
        for path in self.folders.iter().chain(self.servers.iter().map(|s| &s.folder)) {
            let path = clean_folder(path);
            all.extend(path.match_indices('/').map(|(i, _)| path[..i].to_owned()));
            if !path.is_empty() {
                all.insert(path);
            }
        }
        all.into_iter().collect()
    }

    /// Renames or moves a folder with everything in it.
    pub fn rename_folder(&mut self, from: &str, to: &str) {
        let to = clean_folder(to);
        // Moving a folder into itself has no meaning.
        if to.is_empty() || inside(&to, from) && to != from {
            return;
        }
        // Keep the parents, which may only exist because of this folder.
        self.folders = self.all_folders();
        for path in self.folders.iter_mut().chain(self.servers.iter_mut().map(|s| &mut s.folder)) {
            if inside(path, from) {
                *path = format!("{to}{}", &path[from.len()..]);
            }
        }
        self.folders.sort();
        self.folders.dedup();
    }

    pub fn servers_in(&self, folder: &str) -> usize {
        self.servers.iter().filter(|s| inside(&s.folder, folder)).count()
    }

    /// Deletes a folder with everything in it.
    pub fn delete_folder(&mut self, folder: &str) {
        self.folders = self.all_folders();
        self.folders.retain(|f| !inside(f, folder));
        self.servers.retain(|s| !inside(&s.folder, folder));
    }
}

fn inside(path: &str, folder: &str) -> bool {
    path.strip_prefix(folder).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Removes empty and padded parts, as in `/Work//web /`.
pub fn clean_folder(path: &str) -> String {
    path.split('/').map(str::trim).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("/")
}

/// Reads `user@host:port`, where user and port may be left out. IPv6 addresses with a port
/// need brackets.
pub fn parse_address(text: &str) -> Result<Server, String> {
    let text = text.trim();
    let text = text.strip_prefix("ssh://").unwrap_or(text).trim_end_matches('/');
    // The host cannot hold an @, but some usernames do.
    let (user, rest) = text.rsplit_once('@').unwrap_or(("", text));
    let (host, port) = if let Some(rest) = rest.strip_prefix('[') {
        let (host, after) = rest.split_once(']').ok_or("The closing ] is missing.")?;
        (host, after.strip_prefix(':'))
    } else {
        match rest.split_once(':') {
            Some((host, port)) if !port.contains(':') => (host, Some(port)),
            _ => (rest, None),
        }
    };
    if host.is_empty() || host.contains(char::is_whitespace) {
        return Err("Type a server name or address, such as me@example.com:22.".into());
    }
    let port = match port {
        None => 22,
        Some(p) => p.parse().ok().filter(|p| *p > 0).ok_or("The port must be a number from 1 to 65535.")?,
    };
    Ok(Server { host: host.into(), port, username: user.into(), ..Default::default() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Server {
        Server {
            name: "web-1".into(),
            folder: "Work/EU".into(),
            host: "web.example".into(),
            password: Some(Secret::new("correct horse é").unwrap()),
            key: KeyChoice::Path("C:/keys/id".into()),
            tunnels: vec![Tunnel { listen_port: 8080, ..Default::default() }],
            theme: Some("Nord".into()),
            ..Default::default()
        }
    }

    #[test]
    fn folders() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path()).unwrap();
        s.servers = vec![sample(), Server { folder: "Works".into(), ..Default::default() }];
        s.folders = vec!["Empty".into()];
        assert_eq!(s.all_folders(), ["Empty", "Work", "Work/EU", "Works"]);
        s.rename_folder("Work/EU", "Work/ Asia /x");
        assert_eq!(s.servers[0].folder, "Work/Asia/x");
        s.rename_folder("Work", "Job");
        assert_eq!((s.servers[0].folder.as_str(), s.servers[1].folder.as_str()), ("Job/Asia/x", "Works"));
        s.rename_folder("Job", "Job/Inside");
        assert_eq!(s.servers_in("Job"), 1);
        s.delete_folder("Job/Asia");
        assert_eq!((s.servers.len(), s.all_folders().contains(&"Job".into())), (1, true));
    }

    #[test]
    fn a_typed_password_is_saved_only_for_the_server_it_worked_on() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path()).unwrap();
        let used = Server { password: None, ..sample() };
        s.servers = vec![used.clone()];
        assert!(s.save_password(&used, "me", Secret::new("p").unwrap()));
        assert_eq!((s.servers[0].username.as_str(), s.servers[0].password.is_some()), ("me", true));
        for edited in [
            Server { host: "other".into(), ..used.clone() },
            Server { port: 23, ..used.clone() },
            Server { username: "you".into(), ..used.clone() },
        ] {
            s.servers = vec![edited.clone()];
            assert!(!s.save_password(&used, "me", Secret::new("p").unwrap()));
            assert_eq!(s.servers, [edited]);
        }
    }

    #[test]
    fn addresses() {
        let parse = |t: &str| parse_address(t).map(|s| (s.username, s.host, s.port));
        let ok = |u: &str, h: &str, p| Ok((u.to_string(), h.to_string(), p));
        assert_eq!(parse("example.com"), ok("", "example.com", 22));
        assert_eq!(parse(" me@example.com:2222 "), ok("me", "example.com", 2222));
        assert_eq!(parse("me@corp@example.com"), ok("me@corp", "example.com", 22));
        assert_eq!(parse("ssh://me@10.0.0.1/"), ok("me", "10.0.0.1", 22));
        assert_eq!(parse("me@[2001:db8::1]:23"), ok("me", "2001:db8::1", 23));
        assert_eq!(parse("2001:db8::1"), ok("", "2001:db8::1", 22));
        for bad in ["", "me@", "a b", "host:0", "host:99999", "host:x", "[::1"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path()).unwrap();
        s.servers.push(sample());
        s.settings.font_size = 13.5;
        s.custom_themes.push(Theme { name: "Mine".into(), ..built_in()[0].clone() });
        s.save().unwrap();
        let t = Store::open(dir.path()).unwrap();
        assert_eq!((&s.servers, &s.settings, &s.custom_themes), (&t.servers, &t.settings, &t.custom_themes));
        assert_eq!(*t.servers[0].password.as_ref().unwrap().reveal().unwrap(), "correct horse é");
        assert_eq!(t.theme_for(&t.servers[0]).name, "Nord");
    }

    #[test]
    fn secrets_are_never_readable() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path()).unwrap();
        s.servers.push(sample());
        s.save().unwrap();
        let text = fs::read_to_string(dir.path().join("servers.json")).unwrap();
        assert!(!text.contains("correct") && !text.contains(&BASE64_STANDARD.encode("correct horse é")));
        let debug = format!("{s:?}");
        assert!(debug.contains("***") && !debug.contains("correct"));
        for (i, _) in text.match_indices("password\": \"") {
            assert!(!debug.contains(&text[i + 12..i + 60]));
        }
    }

    use base64::{Engine, prelude::BASE64_STANDARD};

    #[test]
    fn damaged_secret_is_a_clear_error() {
        let s: Secret = serde_json::from_str("\"AAAA\"").unwrap();
        assert!(matches!(s.reveal(), Err(SecretError::Reveal)));
    }

    #[test]
    fn damaged_file_is_left_alone_and_backup_restores() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("servers.json");
        let mut s = Store::open(dir.path()).unwrap();
        s.servers.push(sample());
        s.save().unwrap();
        s.servers.push(sample());
        s.save().unwrap();
        for broken in ["{\"servers\": [{\"name\": \"we", "", "\0\0\0\0"] {
            fs::write(&file, broken).unwrap();
            let Err(StoreError::Damaged { file: f, backup: Some(b), .. }) = Store::open(dir.path()) else {
                panic!("expected a damaged file with a backup");
            };
            assert_eq!((f, b), (file.clone(), dir.path().join("servers.json.bak")));
            assert_eq!(fs::read_to_string(&file).unwrap(), broken);
        }
        Store::restore_backup(&file).unwrap();
        assert_eq!(Store::open(dir.path()).unwrap().servers.len(), 1);
        assert!(dir.path().join("servers.json.damaged").exists());
    }

    #[test]
    fn unknown_fields_survive() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("servers.json");
        fs::write(&file, r#"{"later": 1, "servers": [{"id": "a", "name": "x", "future": [2]}]}"#).unwrap();
        let mut s = Store::open(dir.path()).unwrap();
        s.servers[0].name = "y".into();
        s.save().unwrap();
        let v: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!((&v["later"], &v["servers"][0]["future"][0]), (&Value::from(1), &Value::from(2)));
    }

    #[test]
    fn deleted_theme_falls_back() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path()).unwrap();
        let server = Server { theme: Some("Gone".into()), ..Default::default() };
        assert_eq!(s.theme_for(&server).name, DEFAULT_THEME);
    }
}

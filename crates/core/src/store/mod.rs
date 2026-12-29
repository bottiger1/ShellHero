//! Saved servers, settings and themes, kept as JSON in one file.

mod key;
mod master;
mod secret;
mod theme;

use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value};

pub use key::StoredKey;
pub use master::{Master, MasterError};
pub use secret::{Secret, SecretError};
pub use theme::{DEFAULT_THEME, Theme, built_in};

use crate::{pacer::Limits, ssh::known_hosts::{HostKey, KnownHosts, OpenSshFile}};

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
    /// The id of a [`StoredKey`].
    Stored(String),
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
    /// Off: the username is kept but asked for each time.
    pub fill_username: bool,
    /// Off: the password is kept but asked for each time.
    pub fill_password: bool,
    /// Off: the key is kept but not used.
    pub use_key: bool,
    pub tunnels: Vec<Tunnel>,
    /// Folders on the server to come back to.
    pub bookmarks: Vec<String>,
    /// The folder that was open last.
    pub last_folder: Option<String>,
    pub proxy: Option<Proxy>,
    /// `None` uses the global setting.
    pub post_quantum: Option<PqMode>,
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
            fill_username: true,
            fill_password: true,
            use_key: true,
            tunnels: Vec::new(),
            bookmarks: Vec::new(),
            last_folder: None,
            proxy: None,
            post_quantum: None,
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileColumn {
    #[default]
    Name,
    Extension,
    Size,
    Permissions,
    Owner,
    Modified,
    Created,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TabKind {
    #[default]
    Terminal,
    Files,
    Servers,
    Tunnels,
    Keys,
    HostKeys,
}

/// A tab to open again.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedTab {
    pub kind: TabKind,
    /// The id of the saved server, for a terminal and for files.
    pub server: String,
    pub name: Option<String>,
    pub folder: Option<String>,
    pub active: bool,
    /// It has no close button.
    pub locked: bool,
}

/// How the files of a server are listed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileList {
    pub sort: FileColumn,
    pub descending: bool,
    /// Of the columns that are there at first.
    pub hidden: Vec<FileColumn>,
    /// This one is only there when asked for, because finding it out is slow.
    pub created: bool,
    /// Only of columns that were resized.
    pub widths: BTreeMap<FileColumn, f32>,
}

impl Default for FileList {
    fn default() -> Self {
        Self { sort: FileColumn::Name, descending: false, hidden: vec![FileColumn::Extension], created: false, widths: BTreeMap::new() }
    }
}

impl FileList {
    pub fn shows(&self, column: FileColumn) -> bool {
        if column == FileColumn::Created { self.created } else { !self.hidden.contains(&column) }
    }

    pub fn show(&mut self, column: FileColumn, on: bool) {
        if column == FileColumn::Created {
            self.created = on;
            if !on && self.sort == column {
                (self.sort, self.descending) = (FileColumn::Name, false);
            }
            return;
        }
        self.hidden.retain(|c| *c != column);
        if !on {
            self.hidden.push(column);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub default_key: Option<PathBuf>,
    /// The id of a [`StoredKey`]. Goes before `default_key`.
    pub default_stored_key: Option<String>,
    pub default_key_passphrase: Option<Secret>,
    pub post_quantum: PqMode,
    /// Names of encryption, key exchange, integrity and server key methods never to use.
    pub rejected_methods: Vec<String>,
    /// What a new server starts with. Its name, host and tunnels are not used.
    pub server_defaults: Option<Server>,
    pub theme: String,
    pub font: String,
    pub font_size: f32,
    pub scrollback: usize,
    /// Zero turns keepalives off.
    pub keepalive_seconds: u32,
    /// Connects again by itself after losing a connection.
    pub reconnect: bool,
    /// Collect small packets instead of sending each at once.
    pub nagle: bool,
    pub drawing: Drawing,
    pub frame_limits: Limits,
    pub import_offered: bool,
    /// The program that opens files of a server.
    pub editor: Option<PathBuf>,
    /// For everything that is copied together, in KB per second. Zero is no limit.
    pub speed_limit: u32,
    /// How many files of one folder are copied at the same time.
    pub copy_at_once: u32,
    /// Folders to come back to on any server.
    pub bookmarks: Vec<String>,
    pub file_list: FileList,
    /// Folders of the list of servers that are closed.
    pub collapsed: Vec<String>,
    /// Opens the tabs of the last time again.
    pub restore_tabs: bool,
    pub open_tabs: Vec<SavedTab>,
    /// Keys the user changed, by what they do. Empty is none.
    pub hotkeys: BTreeMap<String, String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            default_key: None,
            default_stored_key: None,
            default_key_passphrase: None,
            post_quantum: PqMode::Prefer,
            rejected_methods: Vec::new(),
            server_defaults: None,
            theme: DEFAULT_THEME.into(),
            font: "Consolas".into(),
            font_size: 11.,
            scrollback: 10_000,
            keepalive_seconds: 30,
            reconnect: false,
            nagle: false,
            drawing: Drawing::Automatic,
            frame_limits: Limits::default(),
            import_offered: false,
            editor: None,
            speed_limit: 0,
            copy_at_once: 8,
            bookmarks: Vec::new(),
            file_list: FileList::default(),
            collapsed: Vec::new(),
            restore_tabs: false,
            open_tabs: Vec::new(),
            hotkeys: BTreeMap::new(),
            extra: Map::new(),
        }
    }
}

impl Settings {
    /// A server as it is before anything is typed.
    pub fn new_server(&self) -> Server {
        Server {
            id: new_id(),
            name: String::new(),
            host: String::new(),
            tunnels: Vec::new(),
            ..self.server_defaults.clone().unwrap_or_default()
        }
    }

    /// Reads `user@host:port` for a connection that is not saved. What was left out comes from
    /// the defaults, except the password: that must not go to whatever address was typed.
    pub fn quick_server(&self, text: &str) -> Result<Server, String> {
        let typed = read_address(text)?;
        let mut s = Server { host: typed.host, password: None, ..self.new_server() };
        if let Some(port) = typed.port {
            s.port = port;
        }
        if !typed.user.is_empty() {
            (s.username, s.fill_username) = (typed.user, true);
        }
        Ok(s)
    }
}

/// Everything, as it is on disk.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct DataFile {
    settings: Settings,
    folders: Vec<String>,
    folders_arranged: bool,
    servers: Vec<Server>,
    themes: Vec<Theme>,
    keys: Vec<StoredKey>,
    #[serde(skip_serializing_if = "Option::is_none")]
    master: Option<Master>,
    /// Missing until they were taken over from OpenSSH.
    host_keys: Option<Vec<HostKey>>,
    /// That failed, and is tried again at the next start.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    host_keys_pending: bool,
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
    /// Whether `folders` is in the order the user chose. Otherwise they are shown by name.
    pub folders_arranged: bool,
    /// The user's own themes. See [`Store::themes`] for all of them.
    pub custom_themes: Vec<Theme>,
    pub keys: Vec<StoredKey>,
    master: Option<Master>,
    /// Set when the previous copy must not survive the next save.
    replace_backup: bool,
    /// Which servers were accepted. Connections add to it by themselves.
    pub known_hosts: KnownHosts,
    own_host_keys: bool,
    extra: Map<String, Value>,
    saved: Option<String>,
}

impl std::fmt::Debug for Store {
    // Leaves out `saved`, which holds the file as written.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("settings", &self.settings)
            .field("servers", &self.servers)
            .finish_non_exhaustive()
    }
}

const FILE: &str = "ShellHero.json";
/// Its name while the program was called SshTabs.
const FORMER_FILE: &str = "SshTabs.json";
/// Version 0.1 kept these in `%APPDATA%\SshTabs`.
const OLD_FILES: [&str; 3] = ["settings.json", "servers.json", "themes.json"];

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
    /// The folder the program is in.
    pub fn default_dir() -> PathBuf {
        let exe = std::env::current_exe().ok();
        exe.as_deref().and_then(Path::parent).unwrap_or(Path::new(".")).to_owned()
    }

    /// Where earlier versions kept their files.
    pub fn old_dir() -> Option<PathBuf> {
        std::env::var_os("APPDATA").map(|dir| PathBuf::from(dir).join("SshTabs"))
    }

    pub fn open(dir: &Path) -> Result<Self, StoreError> {
        let (data, saved) = load::<DataFile>(&dir.join(FILE))?;
        Ok(Self::with(dir, data, saved))
    }

    /// Like [`Store::open`], but the first time takes over what an earlier version kept in the same
    /// folder under its former name, or in `old`.
    /// The old files stay as they are.
    pub fn open_or_take_over(dir: &Path, old: &Path) -> Result<Self, StoreError> {
        let store = Self::open(dir)?;
        if store.saved.is_some() {
            return Ok(store);
        }
        let (data, former) = load::<DataFile>(&dir.join(FORMER_FILE))?;
        if former.is_some() {
            return Ok(Self::with(dir, data, None));
        }
        let settings = load::<Settings>(&old.join(OLD_FILES[0]))?.0;
        let mut data = load::<DataFile>(&old.join(OLD_FILES[1]))?.0;
        let themes = load::<DataFile>(&old.join(OLD_FILES[2]))?.0;
        (data.settings, data.themes) = (settings, themes.themes);
        data.extra.extend(themes.extra);
        Ok(Self::with(dir, data, None))
    }

    fn with(dir: &Path, mut data: DataFile, saved: Option<String>) -> Self {
        for s in data.servers.iter_mut().chain(&mut data.settings.server_defaults) {
            // One switch for both, until they were split.
            if let Some(Value::Bool(on)) = s.extra.remove("fill_login") {
                (s.fill_username, s.fill_password) = (on, on);
            }
            // Servers could have their own theme.
            s.extra.remove("theme");
        }
        Self {
            dir: dir.into(),
            settings: data.settings,
            servers: data.servers,
            folders: data.folders,
            folders_arranged: data.folders_arranged,
            custom_themes: data.themes,
            keys: data.keys,
            master: data.master,
            replace_backup: false,
            own_host_keys: data.host_keys.is_some() && !data.host_keys_pending,
            known_hosts: KnownHosts::new(data.host_keys.unwrap_or_default()),
            extra: data.extra,
            saved,
        }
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

    /// Copies what OpenSSH knows about the saved servers. Only the first time.
    pub fn take_over_host_keys(&mut self, from: &OpenSshFile) -> std::io::Result<()> {
        if !self.own_host_keys {
            for s in &self.servers {
                self.known_hosts.take_over(from, &s.host, s.port)?;
            }
            self.own_host_keys = true;
        }
        Ok(())
    }

    /// Writes the file if anything changed, keeping one previous copy.
    pub fn save(&mut self) -> Result<(), StoreError> {
        // A form that was open while the master password changed may bring back old copies.
        if !self.is_locked() {
            let _ = self.seal_again();
        }
        let data = DataFile {
            settings: self.settings.clone(),
            folders: self.folders.clone(),
            folders_arranged: self.folders_arranged,
            servers: self.servers.clone(),
            themes: self.custom_themes.clone(),
            keys: self.keys.clone(),
            master: self.master.clone(),
            host_keys: Some(self.known_hosts.all()).filter(|all| self.own_host_keys || !all.is_empty()),
            host_keys_pending: !self.own_host_keys && !self.known_hosts.all().is_empty(),
            extra: self.extra.clone(),
        };
        let text = serde_json::to_string_pretty(&data).expect("settings always convert to JSON");
        if self.saved.as_ref() == Some(&text) {
            return Ok(());
        }
        let file = self.dir.join(FILE);
        let io = |source| StoreError::Io { file: file.clone(), source };
        fs::create_dir_all(&self.dir).map_err(io)?;
        if let Some(previous) = &self.saved {
            replace(&with_suffix(&file, ".bak"), previous).map_err(io)?;
        }
        replace(&file, &text).map_err(io)?;
        if self.replace_backup {
            replace(&with_suffix(&file, ".bak"), &text).map_err(io)?;
            self.replace_backup = false;
        }
        self.saved = Some(text);
        Ok(())
    }

    pub fn key(&self, id: &str) -> Option<&StoredKey> {
        self.keys.iter().find(|k| k.id == id)
    }

    /// Whether another key has this name.
    pub fn key_name_taken(&self, name: &str, id: &str) -> bool {
        self.keys.iter().any(|k| k.id != id && k.name.eq_ignore_ascii_case(name))
    }

    pub fn master(&self) -> Option<&Master> {
        self.master.as_ref()
    }

    /// Whether the master password is needed before saved secrets can be used.
    pub fn is_locked(&self) -> bool {
        self.master.is_some() && !master::is_open()
    }

    fn secrets(&mut self) -> impl Iterator<Item = &mut Option<Secret>> {
        let servers = self.servers.iter_mut().chain(&mut self.settings.server_defaults).flat_map(|s| {
            let proxy = s.proxy.as_mut().map(|p| &mut p.password);
            [&mut s.password, &mut s.key_passphrase].into_iter().chain(proxy)
        });
        servers.chain([&mut self.settings.default_key_passphrase]).chain(self.keys.iter_mut().map(|k| &mut k.secret))
    }

    /// Encrypts every secret the way new ones are. Those that cannot be read stay as they are.
    fn seal_again(&mut self) -> Result<(), MasterError> {
        let mut fresh = Vec::new();
        for s in self.secrets() {
            let plain = s.as_ref().filter(|s| s.needs_master() != master::seals()).and_then(|s| s.reveal().ok());
            fresh.push(plain.map(|p| Secret::new(&p)).transpose().map_err(|_| MasterError::Failed)?);
        }
        for (old, new) in self.secrets().zip(fresh) {
            if new.is_some() {
                *old = new;
            }
        }
        Ok(())
    }

    /// Protects all saved secrets with a password.
    pub fn set_master(&mut self, password: &str, ask_always: bool) -> Result<(), MasterError> {
        if self.master.is_some() {
            return Err(MasterError::AlreadySet);
        }
        let master = Master::create(password, ask_always)?;
        if let Err(e) = self.seal_again() {
            master::retire();
            return Err(e);
        }
        self.master = Some(master);
        // It has the secrets without the password.
        self.replace_backup = true;
        Ok(())
    }

    /// This and what else weakens the protection needs the current password, so that an open window
    /// is not enough.
    pub fn change_master(&mut self, current: &str, password: &str) -> Result<(), MasterError> {
        self.check_master(current)?;
        self.replace_backup = true;
        self.master.as_mut().map_or(Ok(()), |m| m.change(password))
    }

    fn check_master(&self, password: &str) -> Result<(), MasterError> {
        self.master.as_ref().map_or(Ok(()), |m| m.check(password))
    }

    pub fn set_ask_always(&mut self, current: &str, on: bool) -> Result<(), MasterError> {
        self.check_master(current)?;
        self.replace_backup = true;
        self.master.as_mut().map_or(Ok(()), |m| m.set_ask_always(on))
    }

    /// Goes back to Windows' own encryption.
    pub fn remove_master(&mut self, current: &str) -> Result<(), MasterError> {
        self.check_master(current)?;
        if self.is_locked() {
            return Err(MasterError::Failed);
        }
        master::retire();
        self.seal_again()?;
        self.master = None;
        Ok(())
    }

    /// Older files that may hold secrets without the master password. `old` is [`Store::old_dir`].
    pub fn older_copies(&self, old: Option<&Path>) -> Vec<PathBuf> {
        let old = old.into_iter().flat_map(|dir| {
            OLD_FILES[..2].iter().map(|name| dir.join(name)).flat_map(|file| [with_suffix(&file, ".bak"), file])
        });
        let former = self.dir.join(FORMER_FILE);
        let mut files = vec![with_suffix(&self.dir.join(FILE), ".damaged")];
        files.extend([".damaged", ".bak", ""].map(|suffix| with_suffix(&former, suffix)));
        files.extend(old);
        files.retain(|file| file.exists());
        files
    }

    pub fn unlock(&mut self, password: &str) -> Result<(), MasterError> {
        self.master.as_mut().map_or(Ok(()), |m| m.unlock(password))
    }

    /// Unlocks if this PC remembers the master password.
    pub fn unlock_remembered(&self) -> bool {
        self.master.as_ref().is_some_and(Master::unlock_remembered)
    }

    /// For a forgotten master password: gives up everything that needs it.
    pub fn give_up_secrets(&mut self) {
        for s in self.secrets().filter(|s| s.as_ref().is_some_and(Secret::needs_master)) {
            *s = None;
        }
        self.keys.retain(|k| k.secret.is_some());
        self.settings.default_stored_key = None;
        self.master = None;
    }

    /// Uses a stored key wherever this file was used.
    pub fn use_stored_key(&mut self, file: &Path, id: &str) {
        let settings = &mut self.settings;
        if settings.default_key.as_deref() == Some(file) {
            settings.default_stored_key = Some(id.into());
            (settings.default_key, settings.default_key_passphrase) = (None, None);
        }
        for s in self.servers.iter_mut().chain(&mut settings.server_defaults) {
            if matches!(&s.key, KeyChoice::Path(p) if p == file) {
                (s.key, s.key_passphrase) = (KeyChoice::Stored(id.into()), None);
            }
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Every theme, built-in ones first.
    pub fn themes(&self) -> Vec<Theme> {
        built_in().into_iter().chain(self.custom_themes.iter().cloned()).collect()
    }

    /// The theme in use. Falls back when it was deleted.
    pub fn theme(&self) -> Theme {
        let mut themes = self.themes();
        let at = themes.iter().position(|t| t.name == self.settings.theme).unwrap_or(0);
        themes.swap_remove(at)
    }

    pub fn server(&self, id: &str) -> Option<&Server> {
        self.servers.iter().find(|s| s.id == id)
    }

    /// Adds the server, or replaces the one with the same id.
    pub fn put_server(&mut self, server: Server) {
        match self.servers.iter_mut().find(|s| s.id == server.id) {
            // Both are kept by the files tabs, which may have changed them since `server` was read.
            Some(old) => {
                let (bookmarks, last_folder) = (std::mem::take(&mut old.bookmarks), old.last_folder.take());
                *old = Server { bookmarks, last_folder, ..server };
            }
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

    /// Every folder, including parents and those only named by a server, in the order shown.
    pub fn all_folders(&self) -> Vec<String> {
        let mut known = Vec::new();
        let mut add = |path: &str| {
            let path = clean_folder(path);
            let parents = path.match_indices('/').map(|(i, _)| &path[..i]);
            for p in parents.chain([path.as_str()]).filter(|p| !p.is_empty()) {
                if !known.iter().any(|k| k == p) {
                    known.push(p.to_owned());
                }
            }
        };
        self.folders.iter().for_each(|f| add(f));
        // Those only named by a server come last, by name.
        let named: std::collections::BTreeSet<_> = self.servers.iter().map(|s| &s.folder).collect();
        named.into_iter().for_each(|f| add(f));
        if !self.folders_arranged {
            known.sort();
        }
        fn level(parent: &str, known: &[String], all: &mut Vec<String>) {
            for path in known.iter().filter(|p| split(p).0 == parent) {
                all.push(path.clone());
                level(path, known, all);
            }
        }
        let mut all = Vec::with_capacity(known.len());
        level("", &known, &mut all);
        all
    }

    /// The folders beside this one, itself included, in the order shown.
    pub fn beside(&self, folder: &str) -> Vec<String> {
        self.all_folders().into_iter().filter(|f| split(f).0 == split(folder).0).collect()
    }

    /// Moves a folder with everything in it into `parent`, before the folder `before` or else last.
    /// Returns its new path. From then on folders keep the order they have, instead of going by name.
    pub fn place_folder(&mut self, folder: &str, parent: &str, before: Option<&str>) -> Result<String, String> {
        let name = split(folder).1;
        let to = clean_folder(&format!("{parent}/{name}"));
        // Into itself, or before itself.
        if inside(parent, folder) || before == Some(folder) {
            return Ok(folder.into());
        }
        let mut all = self.all_folders();
        if to != folder && all.contains(&to) {
            let place = if parent.is_empty() { "The top level" } else { parent };
            return Err(format!("{place} already has a folder named {name}."));
        }
        let moved: Vec<_> =
            all.extract_if(.., |f| inside(f, folder)).map(|f| format!("{to}{}", &f[folder.len()..])).collect();
        let at = before.and_then(|b| all.iter().position(|f| f == b)).unwrap_or(all.len());
        all.splice(at..at, moved);
        (self.folders, self.folders_arranged) = (all, true);
        self.rename_in_servers(folder, &to);
        Ok(to)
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
        for path in self.folders.iter_mut().filter(|f| inside(f, from)) {
            *path = format!("{to}{}", &path[from.len()..]);
        }
        self.rename_in_servers(from, &to);
        self.folders = self.all_folders();
    }

    fn rename_in_servers(&mut self, from: &str, to: &str) {
        let defaults = self.settings.server_defaults.iter_mut();
        for s in self.servers.iter_mut().chain(defaults).filter(|s| inside(&s.folder, from)) {
            s.folder = format!("{to}{}", &s.folder[from.len()..]);
        }
    }

    pub fn servers_in(&self, folder: &str) -> usize {
        self.servers.iter().filter(|s| inside(&s.folder, folder)).count()
    }

    /// Deletes a folder with everything in it.
    pub fn delete_folder(&mut self, folder: &str) {
        self.folders = self.all_folders();
        self.folders.retain(|f| !inside(f, folder));
        self.servers.retain(|s| !inside(&s.folder, folder));
        if let Some(s) = self.settings.server_defaults.as_mut().filter(|s| inside(&s.folder, folder)) {
            s.folder.clear();
        }
    }
}

/// The folder a folder is in, and its own name.
fn split(folder: &str) -> (&str, &str) {
    folder.rsplit_once('/').unwrap_or(("", folder))
}

fn inside(path: &str, folder: &str) -> bool {
    path.strip_prefix(folder).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Removes empty and padded parts, as in `/Work//web /`.
pub fn clean_folder(path: &str) -> String {
    path.split('/').map(str::trim).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("/")
}

#[derive(Debug, PartialEq, Eq)]
pub struct Address {
    /// Empty when left out.
    pub user: String,
    pub host: String,
    pub port: Option<u16>,
}

/// Reads `user@host:port`, where user and port may be left out. IPv6 addresses with a port
/// need brackets.
pub fn read_address(text: &str) -> Result<Address, String> {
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
    let port = port
        .map(|p| p.parse().ok().filter(|p| *p > 0).ok_or("The port must be a number from 1 to 65535."))
        .transpose()?;
    Ok(Address { user: user.into(), host: host.into(), port })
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
        let parse = |t: &str| read_address(t).map(|a| (a.user, a.host, a.port.unwrap_or(22)));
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
    fn new_servers_start_from_the_defaults() {
        let mut settings = Settings::default();
        assert_eq!(settings.new_server().port, 22);
        let template = Server { port: 2222, username: "admin".into(), use_key: false, ..sample() };
        settings.server_defaults = Some(template);
        let (a, b) = (settings.new_server(), settings.new_server());
        assert_ne!(a.id, b.id);
        assert_eq!((a.name.as_str(), a.host.as_str(), a.tunnels.len()), ("", "", 0));
        assert_eq!((a.port, a.username.as_str(), a.use_key), (2222, "admin", false));
        assert!(a.password.is_some());
    }

    #[test]
    fn quick_connect_uses_the_defaults_for_what_was_not_typed() {
        let mut settings = Settings::default();
        let template = Server { port: 2222, username: "admin".into(), fill_username: false, ..sample() };
        settings.server_defaults = Some(template);
        let quick = |text| settings.quick_server(text).unwrap();
        let s = quick("box");
        assert_eq!((s.host.as_str(), s.port, s.username.as_str(), s.fill_username), ("box", 2222, "admin", false));
        assert!(s.password.is_none());
        let s = quick("me@box:22");
        assert_eq!((s.port, s.username.as_str(), s.fill_username), (22, "me", true));
        assert!(settings.quick_server("").is_err());
    }

    #[test]
    fn host_keys_are_taken_over_once_for_saved_servers() {
        const KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJdD7y3aLq454yWBdwLWbieU1ebz9/cu7/QEXn9OIeZJ";
        let dir = tempfile::tempdir().unwrap();
        let from = OpenSshFile(dir.path().join("known_hosts"));
        fs::write(&from.0, format!("a,b {KEY}\ngit.example {KEY}\n")).unwrap();
        let mut s = Store::open(dir.path()).unwrap();
        s.servers = vec![Server { host: "B".into(), ..Default::default() }];
        s.save().unwrap();
        let mut s = Store::open(dir.path()).unwrap();
        s.take_over_host_keys(&from).unwrap();
        s.save().unwrap();
        let hosts = |s: &Store| s.known_hosts.all().into_iter().map(|k| k.host).collect::<Vec<_>>();
        let mut s = Store::open(dir.path()).unwrap();
        assert_eq!(hosts(&s), ["b"]);
        assert_eq!(s.known_hosts.all()[0].key, KEY);

        // Removed here means removed, whatever OpenSSH's file says.
        s.known_hosts.retain(|_| false);
        s.save().unwrap();
        let mut s = Store::open(dir.path()).unwrap();
        s.take_over_host_keys(&from).unwrap();
        assert!(hosts(&s).is_empty());
    }

    #[test]
    fn taking_over_host_keys_is_tried_again_after_a_failure() {
        const KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJdD7y3aLq454yWBdwLWbieU1ebz9/cu7/QEXn9OIeZJ";
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path()).unwrap();
        s.servers = vec![Server { host: "a".into(), ..Default::default() }];
        // A folder cannot be read as a file.
        assert!(s.take_over_host_keys(&OpenSshFile(dir.path().into())).is_err());
        s.known_hosts = KnownHosts::new(vec![HostKey { host: "new".into(), key: KEY.into(), ..Default::default() }]);
        s.save().unwrap();

        let from = OpenSshFile(dir.path().join("known_hosts"));
        fs::write(&from.0, format!("a {KEY}\n")).unwrap();
        let mut s = Store::open(dir.path()).unwrap();
        s.take_over_host_keys(&from).unwrap();
        s.save().unwrap();
        let s = Store::open(dir.path()).unwrap();
        assert!(s.own_host_keys);
        assert_eq!(s.known_hosts.all().len(), 2);
    }

    #[test]
    fn folders_can_be_arranged() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path()).unwrap();
        s.folders = ["C", "A/y", "A/x", "B"].map(String::from).into();
        s.servers = vec![Server { folder: "A/y".into(), ..Default::default() }];
        assert_eq!(s.all_folders(), ["A", "A/x", "A/y", "B", "C"]);

        // Before another one, last, and into another one.
        assert_eq!(s.place_folder("C", "", Some("A")).unwrap(), "C");
        assert_eq!(s.all_folders(), ["C", "A", "A/x", "A/y", "B"]);
        s.place_folder("A", "", None).unwrap();
        assert_eq!(s.beside("A"), ["C", "B", "A"]);
        assert_eq!(s.place_folder("A/y", "", Some("B")).unwrap(), "y");
        assert_eq!((s.all_folders(), s.servers[0].folder.as_str()), (["C", "y", "B", "A", "A/x"].map(String::from).into(), "y"));
        s.place_folder("B", "A", Some("A/x")).unwrap();
        assert_eq!(s.all_folders(), ["C", "y", "A", "A/B", "A/x"]);

        // Things that make no sense change nothing.
        let before = s.all_folders();
        s.place_folder("A", "A/x", None).unwrap();
        s.place_folder("A", "", Some("A")).unwrap();
        s.folders.push("x".into());
        assert_eq!(s.place_folder("A/x", "", None).unwrap_err(), "The top level already has a folder named x.");
        s.folders.pop();
        assert_eq!(s.all_folders(), before);

        // A new name keeps the place, new folders come last, and all of it is saved.
        s.rename_folder("y", "z");
        s.folders.push("New".into());
        s.save().unwrap();
        let mut s = Store::open(dir.path()).unwrap();
        assert_eq!(s.all_folders(), ["C", "z", "A", "A/B", "A/x", "New"]);
        s.folders_arranged = false;
        assert_eq!(s.beside("z"), ["A", "C", "New", "z"]);
    }

    #[test]
    fn folder_changes_reach_the_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path()).unwrap();
        s.settings.server_defaults = Some(Server { folder: "Work/web".into(), ..Default::default() });
        s.folders = vec!["Work/web".into()];
        s.rename_folder("Work", "Job");
        assert_eq!(s.settings.new_server().folder, "Job/web");
        s.delete_folder("Job");
        assert_eq!(s.settings.new_server().folder, "");
    }

    #[test]
    fn older_files_keep_logging_in_automatically() {
        let s: Server = serde_json::from_str(r#"{"host":"h","username":"me"}"#).unwrap();
        assert!(s.fill_username && s.fill_password && s.use_key);
    }

    #[test]
    fn themes_of_single_servers_are_dropped() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(FILE), r#"{"servers":[{"host":"a","theme":"Nord"}]}"#).unwrap();
        let mut s = Store::open(dir.path()).unwrap();
        s.settings.font_size = 14.;
        s.save().unwrap();
        assert!(!fs::read_to_string(dir.path().join(FILE)).unwrap().contains("Nord"));
    }

    #[test]
    fn the_old_switch_for_both_still_counts() {
        let dir = tempfile::tempdir().unwrap();
        let text = r#"{"servers":[{"host":"a","fill_login":false},{"host":"b","fill_login":true}],
            "settings":{"server_defaults":{"fill_login":false}}}"#;
        fs::write(dir.path().join(FILE), text).unwrap();
        let mut s = Store::open(dir.path()).unwrap();
        let fills = |s: &Server| (s.fill_username, s.fill_password);
        assert_eq!(s.servers.iter().map(fills).collect::<Vec<_>>(), [(false, false), (true, true)]);
        assert_eq!(fills(&s.settings.new_server()), (false, false));
        s.servers[0].fill_username = true;
        s.save().unwrap();
        assert!(!fs::read_to_string(dir.path().join(FILE)).unwrap().contains("fill_login"));
        assert_eq!(fills(&Store::open(dir.path()).unwrap().servers[0]), (true, false));
    }

    #[test]
    fn round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path()).unwrap();
        s.servers.push(sample());
        s.settings.font_size = 13.5;
        s.settings.theme = "Mine".into();
        s.custom_themes.push(Theme { name: "Mine".into(), ..built_in()[0].clone() });
        s.save().unwrap();
        let t = Store::open(dir.path()).unwrap();
        assert_eq!((&s.servers, &s.settings, &s.custom_themes), (&t.servers, &t.settings, &t.custom_themes));
        assert_eq!(*t.servers[0].password.as_ref().unwrap().reveal().unwrap(), "correct horse é");
        assert_eq!(t.theme().name, "Mine");
    }

    #[test]
    fn secrets_are_never_readable() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path()).unwrap();
        s.servers.push(sample());
        s.save().unwrap();
        let text = fs::read_to_string(dir.path().join("ShellHero.json")).unwrap();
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
        let file = dir.path().join("ShellHero.json");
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
            assert_eq!((f, b), (file.clone(), dir.path().join("ShellHero.json.bak")));
            assert_eq!(fs::read_to_string(&file).unwrap(), broken);
        }
        Store::restore_backup(&file).unwrap();
        assert_eq!(Store::open(dir.path()).unwrap().servers.len(), 1);
        assert!(dir.path().join("ShellHero.json.damaged").exists());
    }

    #[test]
    fn unknown_fields_survive() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("ShellHero.json");
        fs::write(&file, r#"{"later": 1, "servers": [{"id": "a", "name": "x", "future": [2]}]}"#).unwrap();
        let mut s = Store::open(dir.path()).unwrap();
        s.servers[0].name = "y".into();
        s.save().unwrap();
        let v: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!((&v["later"], &v["servers"][0]["future"][0]), (&Value::from(1), &Value::from(2)));
    }

    #[test]
    fn data_of_the_first_version_is_taken_over_once() {
        // Spelled out here: these are the names on people's disks.
        const NAMES: [&str; 3] = ["settings.json", "servers.json", "themes.json"];
        let dir = tempfile::tempdir().unwrap();
        let (old, new) = (dir.path().join("old"), dir.path().join("new"));
        // Nothing there: starts empty.
        assert!(Store::open_or_take_over(&new, &old).unwrap().servers.is_empty());

        fs::create_dir(&old).unwrap();
        let write = |i: usize, text: String| fs::write(old.join(NAMES[i]), text).unwrap();
        write(0, r#"{"font_size": 14.0, "later": 1}"#.into());
        let server = serde_json::to_string(&sample()).unwrap();
        write(1, format!(r#"{{"folders": ["A"], "servers": [{server}], "x": 2}}"#));
        write(2, serde_json::json!({ "themes": [Theme { name: "Mine".into(), ..built_in()[0].clone() }], "y": 3 }).to_string());
        let before: Vec<_> = NAMES.map(|f| fs::read(old.join(f)).unwrap()).into();

        let mut s = Store::open_or_take_over(&new, &old).unwrap();
        assert_eq!((s.settings.font_size, s.settings.extra["later"].clone()), (14., 1.into()));
        assert_eq!((s.folders[0].as_str(), s.custom_themes[0].name.as_str()), ("A", "Mine"));
        assert_eq!(*s.servers[0].password.as_ref().unwrap().reveal().unwrap(), "correct horse é");
        assert_eq!((s.extra["x"].clone(), s.extra["y"].clone()), (2.into(), 3.into()));
        s.servers.clear();
        s.save().unwrap();

        // From now on only the new file counts, and the old ones were not touched.
        assert!(Store::open_or_take_over(&new, &old).unwrap().servers.is_empty());
        let after: Vec<_> = NAMES.map(|f| fs::read(old.join(f)).unwrap()).into();
        assert_eq!(before, after);
        assert_eq!(fs::read_dir(&new).unwrap().count(), 1);
    }

    #[test]
    fn data_from_before_the_new_name_is_taken_over_once() {
        let dir = tempfile::tempdir().unwrap();
        let (none, former) = (dir.path().join("none"), dir.path().join("SshTabs.json"));
        let open = || Store::open_or_take_over(dir.path(), &none);
        let mut s = Store::open(dir.path()).unwrap();
        s.servers.push(sample());
        s.save().unwrap();
        fs::rename(dir.path().join("ShellHero.json"), &former).unwrap();
        let before = fs::read(&former).unwrap();

        let mut s = open().unwrap();
        assert_eq!(*s.servers[0].password.as_ref().unwrap().reveal().unwrap(), "correct horse é");
        s.save().unwrap();
        assert!(dir.path().join("ShellHero.json").exists());
        s.servers.clear();
        s.save().unwrap();
        // From now on only the new file counts, and the former one was not touched.
        assert!(open().unwrap().servers.is_empty());
        assert_eq!(fs::read(&former).unwrap(), before);
        assert!(s.older_copies(None).contains(&former));
    }

    #[test]
    fn a_damaged_file_with_the_former_name_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let former = dir.path().join("SshTabs.json");
        fs::write(&former, "{").unwrap();
        let result = Store::open_or_take_over(dir.path(), dir.path());
        assert!(matches!(result, Err(StoreError::Damaged { file, .. }) if file == former));
    }

    #[test]
    fn deleted_theme_falls_back() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path()).unwrap();
        s.settings.theme = "Gone".into();
        assert_eq!(s.theme().name, DEFAULT_THEME);
    }
}

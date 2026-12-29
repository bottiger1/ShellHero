//! Browsing and copying files over a connection that is only for that.
//!
//! The window sends [`Ask`] messages and gets [`Told`] back. Copying happens one job at a time,
//! while folders can still be opened. Nothing that exists is replaced without being told to.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    ffi::OsStr,
    io,
    ops::Deref,
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use futures_util::{StreamExt as _, stream::FuturesUnordered};
use russh::{
    Channel,
    ChannelMsg, ChannelStream,
    client::{self, Handle},
};
use russh_sftp::{
    client::{Config, RawSftpSession, SftpSession, error::Error, fs::Metadata},
    protocol::{FileAttributes, Name, OpenFlags, Packet, SftpString, StatusCode},
};
use tokio::{
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    sync::{mpsc, oneshot, watch},
    task::JoinSet,
};

use super::{Client, clean};

/// A path on the server. It can hold any bytes, not only text.
pub type RemotePath = SftpString;

#[derive(Debug)]
pub enum Ask {
    /// Shows a folder. An empty path is the user's own. The number comes back with the answer.
    List { path: RemotePath, ticket: u64 },
    /// Gives up reading the folder that was asked for last.
    StopList,
    /// When the things in a folder were made. There is no answer when the server cannot tell.
    Created(RemotePath),
    MakeFolder(RemotePath),
    /// An empty one. Does nothing when the name is taken.
    MakeFile(RemotePath),
    /// Does nothing when the new name is taken.
    Rename { from: RemotePath, to: RemotePath },
    /// Folders with everything in them.
    Delete(Vec<RemotePath>),
    /// Never of links, or of what they lead to.
    Permissions { paths: Vec<RemotePath>, change: Change },
    /// Looks at one file, folder or link, and counts what is in folders. Goes on until nobody
    /// listens any more.
    Properties { path: Option<RemotePath>, folders: Vec<RemotePath>, tell: mpsc::UnboundedSender<Fact> },
    /// Copies files and folders into a folder on the server.
    Upload { from: Vec<PathBuf>, to: RemotePath },
    /// Copies files and folders into a folder on this PC.
    Download { from: Vec<RemotePath>, to: PathBuf },
    /// What to do about files that exist, for a job in [`State::Exists`].
    Decide { id: u64, replace: bool },
    Stop(u64),
    Pause { id: u64, pause: bool },
    /// The most bytes in a second. Zero is no limit.
    Limit { id: u64, limit: u64 },
    /// Gets one file, to be changed on this PC. The number comes back with the answer.
    Fetch { path: RemotePath, to: PathBuf, ticket: u64 },
    /// Puts a changed file back, if the one on the server is still as expected. None is no file.
    Save { from: PathBuf, to: RemotePath, expected: Option<Stamp>, ticket: u64 },
    /// Stops a [`Ask::Fetch`] or [`Ask::Save`] by its number.
    StopEdit(u64),
    /// Forgets the jobs that ended.
    Clear,
}

#[derive(Debug)]
pub enum Told {
    Listed { ticket: u64, result: Result<Listing, String> },
    Created { path: RemotePath, times: Vec<Times> },
    /// A change on the server was made, or not.
    Changed(Result<(), String>),
    Jobs(Vec<Job>),
    Fetched { ticket: u64, result: Result<Stamp, String> },
    Saved { ticket: u64, result: Result<Saved, String> },
    /// How far a fetch or a save is, in bytes.
    Editing { ticket: u64, done: u64, total: u64, pace: Pace },
    /// The first message, for reading files from outside the window.
    Ready(Source),
    /// The server has no file access. Nothing comes after this.
    Refused(String),
}

/// Which files and folders a [`Change`] is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// Nothing inside folders.
    Chosen,
    All,
    Files,
    Folders,
}

/// New permissions for some files and folders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Change {
    /// Which bits to change, and what they become.
    pub mask: u32,
    pub bits: u32,
    pub scope: Scope,
    /// With [`Scope::All`], also changes who may run the files inside.
    pub run_files: bool,
}

impl Change {
    fn mode(&self, old: u32, folder: bool, inside: bool) -> u32 {
        let wanted = match self.scope {
            Scope::Chosen => !inside,
            Scope::All => true,
            Scope::Files => !folder,
            Scope::Folders => folder,
        };
        let mut mask = if wanted { self.mask & 0o7777 } else { 0 };
        if inside {
            // Setuid and the like are only for what was chosen itself.
            mask &= 0o777;
            if !folder && self.scope == Scope::All && !self.run_files {
                mask &= !0o111;
            }
        }
        old & 0o7777 & !mask | self.bits & mask
    }
}

/// An answer to [`Ask::Properties`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fact {
    About(About),
    Inside(Inside),
    Failed(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct About {
    pub mode: Option<u32>,
    pub size: u64,
    pub modified: Option<u32>,
    pub accessed: Option<u32>,
    /// Where a link leads.
    pub target: Option<RemotePath>,
}

/// What folders hold, as far as it is counted. A link counts as a file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Inside {
    pub files: u64,
    pub folders: u64,
    pub bytes: u64,
    /// Folders that this user cannot look into.
    pub unread: u64,
    pub done: bool,
}

/// Tells one version of a file on the server from another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub size: u64,
    pub modified: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Saved {
    Done(Stamp),
    /// Nothing was written, because this is there now.
    Changed(Option<Stamp>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listing {
    pub path: RemotePath,
    pub entries: Vec<Entry>,
    /// When it was read.
    pub read: Instant,
}

/// What a shell on the server says about one thing in a folder. The file protocol itself does not
/// know when something was made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Times {
    name: Vec<u8>,
    created: Option<u32>,
    modified: Option<u32>,
}

impl Listing {
    pub fn add_times(&mut self, times: Vec<Times>) {
        let times: HashMap<_, _> = times.iter().map(|t| (t.name.as_slice(), t)).collect();
        let known = |e: &Entry| times.get(last(e.path.as_bytes())).map(|t| (t.created, t.modified == e.modified));
        // The shell can see other folders under the same path than the file protocol. Some files
        // may have changed since, but not most.
        let same: Vec<_> = self.entries.iter().filter(|e| !e.link).filter_map(known).map(|(_, same)| same).collect();
        if same.iter().filter(|same| **same).count() * 2 < same.len() {
            return;
        }
        for e in &mut self.entries {
            e.created = known(e).and_then(|(created, _)| created);
        }
    }

    /// Takes over what an older list of the same folder knew, until there is news.
    pub fn keep_times(&mut self, old: &Listing) {
        let old: HashMap<_, _> = old.entries.iter().filter_map(|e| Some((&e.path, e.created?))).collect();
        self.entries.iter_mut().filter(|e| e.created.is_none()).for_each(|e| e.created = old.get(&e.path).copied());
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Folder,
    File,
    /// A device, or a link that leads nowhere.
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub path: RemotePath,
    /// Safe to show.
    pub name: String,
    /// For a link, of what it leads to.
    pub kind: Kind,
    pub link: bool,
    /// A link that leads nowhere.
    pub broken: bool,
    pub size: u64,
    /// Seconds since 1970.
    pub modified: Option<u32>,
    /// Comes later than the rest, with [`Told::Created`].
    pub created: Option<u32>,
    pub mode: Option<u32>,
    /// Such as "drwxr-xr-x". Empty when the server does not say, like the owner.
    pub permissions: String,
    /// Such as "root:root", or numbers.
    pub owner: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Waiting,
    Running,
    /// These are there already. The job goes on after [`Ask::Decide`].
    Exists(Vec<String>),
    /// With how many links and devices were left out.
    Done { left_out: usize },
    Stopped,
    Failed(String),
}

impl State {
    pub fn ended(&self) -> bool {
        matches!(self, State::Done { .. } | State::Stopped | State::Failed(_))
    }
}

/// How fast something goes. Zero and nothing while that is not known.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pace {
    /// Bytes in a second, or files and folders.
    pub speed: u64,
    /// Seconds until it is done.
    pub left: Option<u64>,
}

/// Measures over the last seconds, because the speed of each moment jumps.
#[derive(Debug, Default)]
struct Meter(VecDeque<(Instant, u64)>);

impl Meter {
    fn pace(&mut self, now: Instant, done: u64, total: u64) -> Pace {
        self.0.push_back((now, done));
        while self.0.len() > 2 && now - self.0[0].0 > Duration::from_secs(5) {
            self.0.pop_front();
        }
        let (since, before) = self.0[0];
        let time = (now - since).as_secs_f64();
        let count = done.saturating_sub(before) as f64;
        if time < 1. || count == 0. {
            return Pace::default();
        }
        let left = (total.saturating_sub(done) as f64 * time / count).ceil();
        Pace { speed: (count / time) as u64, left: Some(left as u64) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Task {
    Upload,
    Download,
    Delete,
    Permissions,
}

impl Task {
    pub fn copies(self) -> bool {
        matches!(self, Task::Upload | Task::Download)
    }
}

/// One file or folder being copied, or some being deleted or changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Job {
    pub id: u64,
    pub name: String,
    pub task: Task,
    /// Bytes, or files and folders to delete or change. The total is only known once it runs.
    pub done: u64,
    pub total: u64,
    pub pace: Pace,
    pub paused: bool,
    /// The most bytes in a second. Zero is no limit.
    pub limit: u64,
    pub state: State,
}

/// Keeps copying below a number of bytes in a second.
#[derive(Debug)]
struct Speed {
    limit: watch::Sender<u64>,
    /// When all that was let through is paid for.
    free: Mutex<Option<Instant>>,
}

impl Default for Speed {
    fn default() -> Self {
        Self { limit: watch::channel(0).0, free: Mutex::new(None) }
    }
}

impl Speed {
    fn set(&self, limit: u64) {
        self.limit.send_if_modified(|old| {
            *self.free.lock().unwrap() = None;
            std::mem::replace(old, limit) != limit
        });
    }

    /// How much to copy at once, so that it goes evenly.
    fn chunk(&self) -> usize {
        match *self.limit.borrow() {
            0 => CHUNK,
            limit => usize::try_from(limit / 4).unwrap_or(CHUNK).clamp(1024, CHUNK),
        }
    }

    /// Waits until this much may have been copied.
    async fn pass(&self, bytes: usize) {
        let mut changes = self.limit.subscribe();
        let limit = *changes.borrow_and_update();
        if limit == 0 {
            return;
        }
        // It may have been read before there was a limit, which is no reason to wait for minutes.
        let bytes = (bytes as u64).min(limit);
        let until = {
            let (mut free, now) = (self.free.lock().unwrap(), Instant::now());
            // What was not used for a moment is not lost, or it would never quite reach the limit.
            let from = free.map_or(now, |free| free.max(now - Duration::from_millis(250)));
            *free.insert(from + Duration::from_secs_f64(bytes as f64 / limit as f64))
        };
        tokio::select! {
            () = tokio::time::sleep_until(until.into()) => {}
            _ = changes.changed() => {}
        }
    }
}

const CHUNK: usize = 256 * 1024;

/// Counts for all connections together.
static ALL: LazyLock<Speed> = LazyLock::new(Speed::default);

/// Sets the most bytes in a second for everything that is copied, in both directions together.
/// Zero is no limit.
pub fn limit_all(limit: u64) {
    ALL.set(limit);
}

/// The window's end.
pub struct Files {
    pub asks: mpsc::UnboundedSender<Ask>,
    /// Ends when the connection does.
    pub told: mpsc::UnboundedReceiver<Told>,
}

/// The connection's end, sent with [`super::Command::Files`].
#[derive(Debug)]
pub struct Desk {
    asks: mpsc::UnboundedReceiver<Ask>,
    told: mpsc::UnboundedSender<Told>,
}

pub fn files() -> (Files, Desk) {
    let (asks, asked) = mpsc::unbounded_channel();
    let (tell, told) = mpsc::unbounded_channel();
    (Files { asks, told }, Desk { asks: asked, told: tell })
}

/// Whether a character can make a name look like another one, such as by turning its end around.
fn disguises(c: char) -> bool {
    c.is_control() || matches!(c, '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
}

/// A name without anything that could make it look like something else.
pub fn shown(name: &[u8]) -> String {
    let name = String::from_utf8_lossy(name);
    name.chars().map(|c| if disguises(c) { char::REPLACEMENT_CHARACTER } else { c }).collect()
}

fn last(path: &[u8]) -> &[u8] {
    let path = path.strip_suffix(b"/").unwrap_or(path);
    path.rsplit(|b| *b == b'/').next().unwrap_or(path)
}

/// The name at the end of a path, safe to show.
pub fn name_of(path: &RemotePath) -> String {
    shown(last(path.as_bytes()))
}

/// The name at the end of a path, safe as the name of a file on this PC.
pub fn local_name_of(path: &RemotePath) -> String {
    local_name(last(path.as_bytes()))
}

/// The folder a path is in. The top is in itself.
pub fn parent(path: &RemotePath) -> RemotePath {
    let path = path.as_bytes();
    let path = path.strip_suffix(b"/").unwrap_or(path);
    match path.iter().rposition(|b| *b == b'/') {
        None | Some(0) => RemotePath::from("/"),
        Some(i) => RemotePath::from(&path[..i]),
    }
}

/// A name from the server that is safe as the name of one file here: it cannot lead to another
/// folder or a device, and Windows accepts it.
fn local_name(name: &[u8]) -> String {
    let name: String = String::from_utf8_lossy(name)
        .chars()
        .map(|c| if disguises(c) || "<>:\"/\\|?*".contains(c) { '_' } else { c })
        .collect();
    // Windows drops these, which would make it another name.
    let name = name.trim_end_matches(['.', ' ']);
    let base = name.split('.').next().unwrap_or_default().trim_end().to_uppercase();
    let numbered = |s: &str| {
        base.strip_prefix(s).is_some_and(|n| n.chars().count() == 1 && n.contains(|c| "0123456789¹²³".contains(c)))
    };
    let device = matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") || numbered("COM") || numbered("LPT");
    if name.is_empty() || device { format!("_{name}") } else { name.to_owned() }
}

fn say(e: &Error) -> String {
    match e {
        Error::Status(s) => match s.status_code {
            StatusCode::NoSuchFile => "It does not exist.".into(),
            StatusCode::PermissionDenied => "Permission denied.".into(),
            StatusCode::OpUnsupported => "The server does not support this.".into(),
            _ => match clean(&s.error_message) {
                text if text.is_empty() || text == "Failure" => "The server could not do it.".into(),
                text => format!("The server says: {text}"),
            },
        },
        Error::Limited(why) => why.clone(),
        Error::Timeout => "The server did not answer.".into(),
        Error::IO(_) | Error::UnexpectedBehavior(_) => "The connection was lost.".into(),
        e => format!("{e}."),
    }
}

fn say_io(e: &io::Error) -> String {
    match e.get_ref().and_then(|e| e.downcast_ref::<Error>()) {
        Some(e) => say(e),
        None => clean(&e.to_string()),
    }
}

/// Why a job did not finish.
#[derive(Debug)]
enum Halt {
    Stopped,
    /// By name, and all the places that may be replaced if the user agrees.
    Exists(Vec<String>, Places),
    Failed(String),
}

impl Halt {
    fn text(self) -> String {
        match self {
            Halt::Failed(why) => why,
            _ => "Stopped.".into(),
        }
    }
}

impl From<Error> for Halt {
    fn from(e: Error) -> Self {
        Halt::Failed(say(&e))
    }
}

impl From<io::Error> for Halt {
    fn from(e: io::Error) -> Self {
        Halt::Failed(say_io(&e))
    }
}

/// Says which file the problem was with.
fn about<T>(name: impl std::fmt::Display, result: Result<T, Halt>) -> Result<T, Halt> {
    result.map_err(|e| match e {
        Halt::Failed(why) => Halt::Failed(format!("{name}: {why}")),
        e => e,
    })
}

const REFUSED: &str = "This server does not offer files over SSH (SFTP).";

/// The server's files.
struct Server {
    files: SftpSession,
    /// For reading folders bit by bit. The other one takes in all of a folder, however large the
    /// server makes it.
    folders: RawSftpSession,
    /// The server can change permissions without following links.
    lsetstat: bool,
    /// It has done so. Some say they can, but their system cannot.
    lsetstat_works: AtomicBool,
}

const LSETSTAT: &str = "lsetstat@openssh.com";

impl Deref for Server {
    type Target = SftpSession;

    fn deref(&self) -> &SftpSession {
        &self.files
    }
}

/// How much of the server's folders is taken in for one thing the user does. Clones share it.
#[derive(Clone)]
struct Room {
    entries: Arc<AtomicUsize>,
    bytes: Arc<AtomicUsize>,
    /// Nobody waits for it any more.
    stop: Arc<AtomicBool>,
}

impl Room {
    fn new() -> Self {
        Self { entries: Arc::new(MOST_STEPS.into()), bytes: Arc::new((256 * 1024 * 1024).into()), stop: Arc::default() }
    }

    /// Makes room for a part of this folder.
    fn take(&mut self, folder: &RemotePath, name: &Name) -> Result<(), Error> {
        if self.stop.load(Ordering::Relaxed) {
            return Err(Error::Limited("Stopped.".into()));
        }
        let folder = folder.as_bytes().len();
        // Every entry is kept with its whole path, and that of the copy on this PC, where a byte
        // can become three.
        let path = |f: &russh_sftp::protocol::File| folder + 1 + f.filename.as_bytes().len();
        if name.files.iter().any(|f| path(f) > LONGEST_PATH) {
            return Err(Error::Limited(TOO_LONG.into()));
        }
        let bytes: usize = name.files.iter().map(|f| 300 + 4 * path(f) + f.longname.len()).sum();
        // An empty answer counts too, or a server could go on with those.
        let fits = |left: &AtomicUsize, n| left.try_update(Ordering::Relaxed, Ordering::Relaxed, |left| left.checked_sub(n)).is_ok();
        if fits(&self.entries, name.files.len().max(1)) && fits(&self.bytes, bytes) { Ok(()) } else { Err(Error::Limited(TOO_MANY.into())) }
    }
}

impl Server {
    /// The path without links on the way to the last part.
    async fn place(&self, path: &RemotePath) -> Result<RemotePath, Error> {
        let bytes = path.as_bytes();
        let (folder, name) = match bytes.iter().rposition(|b| *b == b'/') {
            Some(at) => (&bytes[..at.max(1)], &bytes[at + 1..]),
            None => (&b"."[..], bytes),
        };
        Ok(self.canonicalize(RemotePath::from(folder)).await?.join(SftpString::from(name)))
    }

    /// Fails when there is a link anywhere in what was a path without them. Someone else could
    /// have put one there since the folder was read.
    async fn still_there(&self, path: &RemotePath) -> Result<(), Error> {
        // Some servers only tidy the path, so what is there is looked at too.
        let (real, m) = tokio::try_join!(self.canonicalize(path.clone()), self.symlink_metadata(path.clone()))?;
        if real == *path && !m.is_symlink() { Ok(()) } else { Err(Error::Limited(REPLACED.into())) }
    }

    /// Changes the permissions of a file or folder, not of what a link leads to. A path is all the
    /// server can be given, so a link made right after the check could still be followed: on the
    /// way to it, or without "lsetstat" also in its place.
    async fn set_mode(&self, path: RemotePath, mode: u32) -> Result<(), Error> {
        self.still_there(&path).await?;
        if self.lsetstat {
            let name = path.as_bytes();
            let mut data = (name.len() as u32).to_be_bytes().to_vec();
            data.extend(name);
            // Only the permissions are given.
            data.extend(4u32.to_be_bytes());
            data.extend(mode.to_be_bytes());
            match self.folders.extended(LSETSTAT, data).await? {
                Packet::Status(s) if s.status_code == StatusCode::Ok => {
                    self.lsetstat_works.store(true, Ordering::Relaxed);
                    return Ok(());
                }
                // Where it never worked, the older way is left.
                Packet::Status(s)
                    if matches!(s.status_code, StatusCode::Failure | StatusCode::OpUnsupported)
                        && !self.lsetstat_works.load(Ordering::Relaxed) => {}
                Packet::Status(s) => return Err(s.into()),
                _ => return Err(Error::UnexpectedPacket),
            }
            // It may have failed because of a link.
            self.still_there(&path).await?;
        }
        self.set_metadata(path, FileAttributes { permissions: Some(mode), ..FileAttributes::empty() }).await
    }

    /// What copying a file or folder to a place on this PC would make, and how much is left out.
    async fn steps(&self, from: RemotePath, to: PathBuf) -> Result<(Vec<Step<RemotePath, PathBuf>>, usize), Halt> {
        let m = self.metadata(from.clone()).await?;
        match kind(&m) {
            Kind::Folder => {}
            Kind::File => return Ok((vec![Step::File { from, to, size: m.len(), modified: m.mtime }], 0)),
            Kind::Other => return Err(Halt::Failed("This is not a file.".into())),
        }
        let mut steps = vec![Step::Folder(to.clone())];
        let mut left_out = 0;
        let (mut folders, mut room) = (vec![(from, to)], Room::new());
        while let Some((from, to)) = folders.pop() {
            // Names that only differ in case are the same here.
            let mut taken = Names::default();
            for (path, m) in read(self, &from, &mut room).await? {
                let mut target = m.clone();
                if m.is_symlink() {
                    target = match self.metadata(path.clone()).await {
                        Ok(m) => m,
                        Err(Error::Status(_)) => {
                            left_out += 1;
                            continue;
                        }
                        Err(e) => return Err(e.into()),
                    };
                }
                let what = kind(&target);
                // A link to a folder can lead back to where it is.
                if what == Kind::Other || (what == Kind::Folder && m.is_symlink()) {
                    left_out += 1;
                    continue;
                }
                let to = to.join(taken.free(&local_name_of(&path)));
                if what == Kind::Folder {
                    steps.push(Step::Folder(to.clone()));
                    folders.push((path, to));
                } else {
                    steps.push(Step::File { from: path, to, size: target.len(), modified: target.mtime });
                }
            }
        }
        Ok((steps, left_out))
    }
}

/// The server answers requests for files on this channel.
async fn channel(handle: &Handle<Client>) -> Result<ChannelStream<client::Msg>, String> {
    let mut channel = handle.channel_open_session().await.map_err(|_| "The server refused another session on this connection.")?;
    channel.request_subsystem(true, "sftp").await.map_err(|_| REFUSED)?;
    loop {
        match channel.wait().await {
            Some(ChannelMsg::Success) => break,
            Some(ChannelMsg::WindowAdjusted { .. }) => {}
            _ => return Err(REFUSED.into()),
        }
    }
    Ok(channel.into_stream())
}

async fn open(handle: &Handle<Client>) -> Result<Server, String> {
    // The answers to a slow connection's queue of requests can take long. A dead connection is
    // noticed elsewhere, and every job can be stopped.
    let config = || Config { request_timeout_secs: 300, max_concurrent_reads: 8, ..Default::default() };
    let files = SftpSession::new_with_config(channel(handle).await?, config()).await.map_err(|_| REFUSED)?;
    let folders = RawSftpSession::new_with_config(channel(handle).await?, config());
    let version = folders.init().await.map_err(|_| REFUSED)?;
    let lsetstat = version.extensions.get(LSETSTAT).is_some_and(|v| v == "1");
    Ok(Server { files, folders, lsetstat, lsetstat_works: AtomicBool::new(false) })
}

/// Reads the server's files for another program, such as Explorer. Its functions wait for the
/// server, so they are not for the window's own thread.
#[derive(Clone)]
pub struct Source {
    sftp: Arc<Server>,
    runtime: tokio::runtime::Handle,
    alive: watch::Receiver<()>,
}

impl std::fmt::Debug for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("Source")
    }
}

/// Something a copy consists of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// Where it goes, seen from the folder everything is copied to. Safe on this PC.
    pub to: PathBuf,
    /// Nothing for a folder.
    pub from: Option<RemotePath>,
    pub size: u64,
    pub modified: Option<u32>,
}

impl Source {
    /// Everything in these files and folders, each folder before what is in it. Also how many
    /// links and devices are left out.
    pub fn everything(&self, from: &[RemotePath]) -> Result<(Vec<Item>, usize), String> {
        let work = async {
            let (mut items, mut left_out, mut taken) = (Vec::new(), 0, Names::default());
            for path in from {
                let to = taken.free(&local_name_of(path));
                let (steps, left) = about(name_of(path), self.sftp.steps(path.clone(), to.into()).await)?;
                left_out += left;
                items.extend(steps.into_iter().map(|step| match step {
                    Step::Folder(to) => Item { to, from: None, size: 0, modified: None },
                    Step::File { from, to, size, modified } => Item { to, from: Some(from), size, modified },
                }));
                if items.len() > MOST_STEPS {
                    return Err(Halt::Failed(TOO_MANY.into()));
                }
            }
            Ok((items, left_out))
        };
        let mut alive = self.alive.clone();
        self.runtime.block_on(async {
            tokio::select! {
                result = work => result.map_err(Halt::text),
                _ = alive.changed() => Err(super::LOST.into()),
            }
        })
    }

    /// Reads a file from this place on. It stops when the result is dropped.
    pub fn read(&self, from: RemotePath, at: u64) -> Reader {
        let (send, chunks) = mpsc::channel(4);
        let (sftp, mut alive) = (self.sftp.clone(), self.alive.clone());
        self.runtime.spawn(async move {
            let work = async {
                let mut file = sftp.open(from).await?;
                if at > 0 {
                    file.seek(io::SeekFrom::Start(at)).await?;
                }
                loop {
                    let mut chunk = vec![0; ALL.chunk()];
                    let n = file.read(&mut chunk).await?;
                    chunk.truncate(n);
                    ALL.pass(n).await;
                    if send.send(Ok(chunk)).await.is_err() || n == 0 {
                        return Ok::<_, Halt>(());
                    }
                }
            };
            tokio::select! {
                result = work => if let Err(e) = result {
                    let _ = send.send(Err(e.text())).await;
                },
                _ = alive.changed() => {}
                () = send.closed() => {}
            }
        });
        Reader { chunks, chunk: Vec::new(), used: 0, ended: false }
    }
}

pub struct Reader {
    /// An empty one is the end of the file. Without it something went wrong.
    chunks: mpsc::Receiver<Result<Vec<u8>, String>>,
    chunk: Vec<u8>,
    used: usize,
    ended: bool,
}

impl Reader {
    /// Waits for data. Less than asked for means the end of the file.
    pub fn read(&mut self, to: &mut [u8]) -> Result<usize, String> {
        let mut done = 0;
        while done < to.len() && !self.ended {
            if self.used == self.chunk.len() {
                self.chunk = self.chunks.blocking_recv().unwrap_or_else(|| Err(super::LOST.into()))?;
                (self.used, self.ended) = (0, self.chunk.is_empty());
            }
            let n = (self.chunk.len() - self.used).min(to.len() - done);
            to[done..done + n].copy_from_slice(&self.chunk[self.used..self.used + n]);
            (self.used, done) = (self.used + n, done + n);
        }
        Ok(done)
    }
}

#[derive(Clone, Debug)]
enum What {
    Upload { from: PathBuf, to: RemotePath },
    Download { from: RemotePath, to: PathBuf },
    Delete(Vec<RemotePath>),
    Permissions(Vec<RemotePath>, Change),
}

/// Files by their whole path, here or on the server.
type Places = HashSet<Vec<u8>>;

struct Work {
    job: Job,
    what: What,
    replace: Option<bool>,
    /// What the user was asked about. An answer counts for nothing else.
    asked: Places,
    pause: watch::Sender<bool>,
    speed: Arc<Speed>,
    since: Instant,
    meter: Meter,
    /// Most of what is deleted is gone before anyone could look at a progress bar.
    shown: bool,
}

/// What a running job and the desk share.
#[derive(Clone)]
struct Progress {
    done: Arc<AtomicU64>,
    total: Arc<AtomicU64>,
    stop: watch::Receiver<bool>,
    pause: watch::Receiver<bool>,
    speed: Arc<Speed>,
}

impl Progress {
    /// For something that cannot be paused.
    fn new(stop: watch::Receiver<bool>) -> Self {
        Self { done: Arc::default(), total: Arc::default(), stop, pause: watch::channel(false).1, speed: Arc::default() }
    }

    /// Runs something until the user stops the job.
    async fn or_stop<T>(&self, work: impl Future<Output = Result<T, Halt>>) -> Result<T, Halt> {
        let mut stop = self.stop.clone();
        tokio::select! {
            biased;
            _ = stop.wait_for(|stop| *stop) => Err(Halt::Stopped),
            result = work => result,
        }
    }

    fn add(&self, bytes: u64) {
        self.done.fetch_add(bytes, Ordering::Relaxed);
    }

    /// Left out, which says nothing about the speed.
    fn skip(&self, bytes: u64) {
        self.total.fetch_sub(bytes, Ordering::Relaxed);
    }

    /// Something to copy into, as large as should be copied at once.
    fn buffer(&self) -> Vec<u8> {
        vec![0; self.speed.chunk().min(ALL.chunk())]
    }

    /// Counts what was copied, and waits as long as the user wants.
    async fn copied(&self, bytes: usize) {
        self.add(bytes as u64);
        self.speed.pass(bytes).await;
        ALL.pass(bytes).await;
        let _ = self.pause.clone().wait_for(|pause| !*pause).await;
    }

    fn now(&self) -> (u64, u64) {
        (self.done.load(Ordering::Relaxed), self.total.load(Ordering::Relaxed))
    }
}

struct Running {
    id: u64,
    task: tokio::task::Id,
    progress: Progress,
    stop: watch::Sender<bool>,
}

/// A file on its way to or from an editor.
struct Editing {
    ticket: u64,
    task: tokio::task::Id,
    progress: Progress,
    stop: watch::Sender<bool>,
    told: (u64, u64, Pace),
    meter: Meter,
}

/// How long removing an unfinished file may take.
pub(super) const TIDY_UP: Duration = Duration::from_secs(10);

/// Answers one window until it closes or the connection ends.
pub(super) async fn run(handle: Arc<Handle<Client>>, mut alive: watch::Receiver<()>, mut desk: Desk) {
    let opened = tokio::time::timeout(Duration::from_secs(20), open(&handle)).await;
    let sftp = match opened.unwrap_or_else(|_| Err("The server did not answer.".into())) {
        Ok(sftp) => Arc::new(sftp),
        Err(why) => {
            let _ = desk.told.send(Told::Refused(why));
            return;
        }
    };
    let source = Source { sftp: sftp.clone(), runtime: tokio::runtime::Handle::current(), alive: alive.clone() };
    let _ = desk.told.send(Told::Ready(source));
    let mut work: Vec<Work> = Vec::new();
    let mut next_id = 0;
    // One that copies and one that deletes or changes, and those that are paused.
    let mut running: Vec<Running> = Vec::new();
    // All of them end with this function.
    let mut jobs = JoinSet::new();
    let mut edits = JoinSet::new();
    let mut editing: Vec<Editing> = Vec::new();
    let mut stop_list = Arc::new(AtomicBool::new(false));
    // Until the server turns out not to have a shell that can tell.
    let knows_times = Arc::new(AtomicBool::new(true));
    // Dropping it ends the question that is under way.
    let mut _asking_times = oneshot::channel::<()>().0;
    let mut small = JoinSet::new();
    let mut tick = tokio::time::interval(Duration::from_millis(200));
    loop {
        let mut news = true;
        tokio::select! {
            ask = desk.asks.recv() => {
                let Some(ask) = ask else {
                    // Leaves no unfinished file on the server.
                    running.iter().map(|r| &r.stop).chain(editing.iter().map(|e| &e.stop)).for_each(|stop| {
                        let _ = stop.send(true);
                    });
                    let ended = async {
                        while jobs.join_next().await.is_some() {}
                        while edits.join_next().await.is_some() {}
                    };
                    let _ = tokio::time::timeout(TIDY_UP, ended).await;
                    return;
                };
                match ask {
                    Ask::Upload { from, to } => for from in from {
                        let Some(name) = from.file_name().map(OsStr::to_string_lossy) else { continue };
                        let to = to.join(name.as_bytes());
                        next_id += 1;
                        work.push(Work::new(next_id, shown(name.as_bytes()), What::Upload { from, to }));
                    },
                    Ask::Download { from, to } => for from in from {
                        next_id += 1;
                        let to = to.join(local_name_of(&from));
                        work.push(Work::new(next_id, name_of(&from), What::Download { from, to }));
                    },
                    Ask::Delete(paths) => if !paths.is_empty() {
                        next_id += 1;
                        work.push(Work::new(next_id, name_all(&paths), What::Delete(paths)));
                    },
                    Ask::Permissions { paths, change } => if !paths.is_empty() {
                        next_id += 1;
                        work.push(Work::new(next_id, name_all(&paths), What::Permissions(paths, change)));
                    },
                    Ask::Properties { path, folders, tell } => {
                        news = false;
                        let sftp = sftp.clone();
                        small.spawn(async move {
                            tokio::select! {
                                () = tell.closed() => {}
                                () = properties(&sftp, path, folders, &tell) => {}
                            }
                        });
                    }
                    Ask::Pause { id, pause } => for w in work.iter_mut().filter(|w| w.job.id == id) {
                        w.job.paused = pause;
                        w.pause.send_replace(pause);
                    },
                    Ask::Limit { id, limit } => for w in work.iter_mut().filter(|w| w.job.id == id) {
                        w.job.limit = limit;
                        w.speed.set(limit);
                    },
                    Ask::StopEdit(ticket) => {
                        news = false;
                        editing.iter().filter(|e| e.ticket == ticket).for_each(|e| {
                            let _ = e.stop.send(true);
                        });
                    }
                    Ask::StopList => {
                        news = false;
                        stop_list.store(true, Ordering::Relaxed);
                    }
                    Ask::List { path, ticket } => {
                        news = false;
                        // Only the latest one matters.
                        stop_list.store(true, Ordering::Relaxed);
                        stop_list = Arc::default();
                        let (sftp, told, stop) = (sftp.clone(), desk.told.clone(), stop_list.clone());
                        small.spawn(async move {
                            let name = shown(path.as_bytes());
                            let result = list(&sftp, path, stop).await;
                            let result = result.map_err(|e| format!("{name}: {}", say(&e)).trim_start_matches(": ").into());
                            let _ = told.send(Told::Listed { ticket, result });
                        });
                    }
                    Ask::Created(path) => {
                        news = false;
                        if knows_times.load(Ordering::Relaxed) {
                            let (handle, told, knows) = (handle.clone(), desk.told.clone(), knows_times.clone());
                            let (asking, given_up) = oneshot::channel();
                            _asking_times = asking;
                            small.spawn(async move {
                                match times(&handle, &path, given_up).await {
                                    Some(times) if times.is_empty() => {}
                                    Some(times) => { let _ = told.send(Told::Created { path, times }); }
                                    None => knows.store(false, Ordering::Relaxed),
                                }
                            });
                        }
                    }
                    Ask::Decide { id, replace } => for w in work.iter_mut().filter(|w| w.job.id == id) {
                        if let State::Exists(_) = w.job.state {
                            (w.job.state, w.replace) = (State::Waiting, Some(replace));
                        }
                    },
                    Ask::Stop(id) => {
                        if let Some(r) = running.iter().find(|r| r.id == id) {
                            let _ = r.stop.send(true);
                        } else {
                            work.iter_mut().filter(|w| w.job.id == id && !w.job.state.ended()).for_each(|w| w.job.state = State::Stopped);
                        }
                    }
                    Ask::Clear => work.retain(|w| !w.job.state.ended()),
                    ask @ (Ask::Fetch { .. } | Ask::Save { .. }) => {
                        news = false;
                        next_id += 1;
                        let (Ask::Fetch { ticket, .. } | Ask::Save { ticket, .. }) = ask else { continue };
                        let (stop, stopped) = watch::channel(false);
                        let progress = Progress::new(stopped);
                        let shared = progress.clone();
                        let copy = Copy { sftp: sftp.clone(), id: next_id, replace: None, asked: Places::new(), progress };
                        let told = desk.told.clone();
                        let task = edits.spawn(async move { let _ = told.send(copy.edit(ask).await); }).id();
                        editing.push(Editing { ticket, task, progress: shared, stop, told: Default::default(), meter: Meter::default() });
                    }
                    ask => {
                        news = false;
                        let (sftp, told) = (sftp.clone(), desk.told.clone());
                        small.spawn(async move { let _ = told.send(answer(&sftp, ask).await); });
                    }
                }
            }
            _ = alive.changed() => return,
            Some(ended) = jobs.join_next_with_id(), if !jobs.is_empty() => {
                let (task, ended) = match ended {
                    Ok((task, result)) => (task, Ok(result)),
                    Err(e) => (e.id(), Err(e)),
                };
                let Some(r) = running.iter().position(|r| r.task == task).map(|i| running.swap_remove(i)) else { continue };
                if let Some(w) = work.iter_mut().find(|w| w.job.id == r.id) {
                    w.follow(&r.progress);
                    w.shown = true;
                    w.job.state = match ended {
                        Ok(Err(Halt::Exists(names, places))) => {
                            w.asked = places;
                            State::Exists(names)
                        }
                        Ok(Ok(left_out)) => State::Done { left_out },
                        Ok(Err(Halt::Stopped)) => State::Stopped,
                        Ok(Err(Halt::Failed(why))) => State::Failed(why),
                        Err(_) => State::Failed("An error inside the app.".into()),
                    };
                    if w.job.task != Task::Download && w.job.state.ended() {
                        let _ = desk.told.send(Told::Changed(Ok(())));
                    }
                }
                // There is nothing left to say about it.
                work.retain(|w| w.job.id != r.id || w.job.task.copies() || !matches!(w.job.state, State::Done { .. }));
            }
            Some(ended) = edits.join_next_with_id(), if !edits.is_empty() => {
                news = false;
                let task = ended.map_or_else(|e| e.id(), |(task, ())| task);
                editing.retain(|e| e.task != task);
            }
            Some(_) = small.join_next(), if !small.is_empty() => news = false,
            _ = tick.tick(), if !running.is_empty() || !editing.is_empty() => {
                news = false;
                for w in &mut work {
                    if !w.shown && w.since.elapsed() > Duration::from_millis(500) {
                        w.shown = true;
                        news = true;
                    }
                    if let Some(r) = running.iter().find(|r| r.id == w.job.id) {
                        news |= w.follow(&r.progress);
                    }
                }
                for e in &mut editing {
                    let (done, total) = e.progress.now();
                    let pace = e.meter.pace(Instant::now(), done, total);
                    if std::mem::replace(&mut e.told, (done, total, pace)) != (done, total, pace) {
                        let _ = desk.told.send(Told::Editing { ticket: e.ticket, done, total, pace });
                    }
                }
            }
        }
        // Deleting and changing do not wait for what is copied, and nothing waits for what is paused.
        for copies in [true, false] {
            let kind = |w: &Work| w.job.task.copies() == copies && !w.job.paused;
            if work.iter().any(|w| kind(w) && w.job.state == State::Running) {
                continue;
            }
            let Some(w) = work.iter_mut().find(|w| kind(w) && w.job.state == State::Waiting) else { continue };
            w.job.state = State::Running;
            let (stop, stopped) = watch::channel(false);
            let progress = Progress { pause: w.pause.subscribe(), speed: w.speed.clone(), ..Progress::new(stopped) };
            let copy = Copy { sftp: sftp.clone(), id: w.job.id, replace: w.replace, asked: w.asked.clone(), progress: progress.clone() };
            let what = w.what.clone();
            let task = jobs.spawn(async move { copy.run(what).await }).id();
            running.push(Running { id: w.job.id, task, progress, stop });
        }
        if news && desk.told.send(Told::Jobs(work.iter().filter(|w| w.shown).map(|w| w.job.clone()).collect())).is_err() {
            return;
        }
    }
}

impl Work {
    fn new(id: u64, name: String, what: What) -> Self {
        let task = match what {
            What::Upload { .. } => Task::Upload,
            What::Download { .. } => Task::Download,
            What::Delete(_) => Task::Delete,
            What::Permissions(..) => Task::Permissions,
        };
        Self {
            job: Job { id, name, task, done: 0, total: 0, pace: Pace::default(), paused: false, limit: 0, state: State::Waiting },
            what,
            replace: None,
            asked: Places::new(),
            pause: watch::channel(false).0,
            speed: Arc::default(),
            since: Instant::now(),
            meter: Meter::default(),
            shown: task.copies(),
        }
    }

    /// Whether there was anything new.
    fn follow(&mut self, progress: &Progress) -> bool {
        let old = (self.job.done, self.job.total, self.job.pace);
        (self.job.done, self.job.total) = progress.now();
        // Counting what there is to do is not a part of doing it.
        if self.job.paused || self.job.done == 0 {
            self.meter = Meter::default();
        }
        self.job.pace = self.meter.pace(Instant::now(), self.job.done, self.job.total);
        old != (self.job.done, self.job.total, self.job.pace)
    }
}

fn name_all(paths: &[RemotePath]) -> String {
    match paths {
        [one] => name_of(one),
        _ => format!("{} items", paths.len()),
    }
}

async fn properties(sftp: &Arc<Server>, path: Option<RemotePath>, folders: Vec<RemotePath>, tell: &mpsc::UnboundedSender<Fact>) {
    if let Some(path) = path {
        let _ = tell.send(match sftp.symlink_metadata(path.clone()).await {
            Ok(m) => Fact::About(About {
                mode: m.permissions,
                size: m.len(),
                modified: m.mtime,
                accessed: m.atime,
                target: if m.is_symlink() { sftp.read_link(path).await.ok() } else { None },
            }),
            Err(e) => Fact::Failed(say(&e)),
        });
    }
    if folders.is_empty() {
        return;
    }
    let (mut inside, mut told) = (Inside::default(), Instant::now());
    let mut waiting = folders;
    // One after the other would take long when the server is far away.
    let (mut reading, room) = (JoinSet::new(), Room::new());
    loop {
        while reading.len() < 8
            && let Some(folder) = waiting.pop()
        {
            let (sftp, mut room) = (sftp.clone(), room.clone());
            reading.spawn(async move { read(&sftp, &folder, &mut room).await });
        }
        let Some(result) = reading.join_next().await else { break };
        match result {
            Ok(Ok(found)) => {
                for (path, m) in found {
                    if m.is_dir() {
                        inside.folders += 1;
                        waiting.push(path);
                    } else {
                        inside.files += 1;
                        inside.bytes = inside.bytes.saturating_add(m.len());
                    }
                }
            }
            Ok(Err(Error::Status(_))) => inside.unread += 1,
            Ok(Err(e)) => {
                let _ = tell.send(Fact::Inside(inside));
                let _ = tell.send(Fact::Failed(say(&e)));
                return;
            }
            Err(_) => return,
        }
        if told.elapsed() > Duration::from_millis(200) {
            told = Instant::now();
            let _ = tell.send(Fact::Inside(inside));
        }
    }
    let _ = tell.send(Fact::Inside(Inside { done: true, ..inside }));
}

async fn answer(sftp: &Arc<Server>, ask: Ask) -> Told {
    let changed = |result: Result<(), Error>, name: String| Told::Changed(result.map_err(|e| format!("{name}: {}", say(&e))));
    match ask {
        Ask::MakeFolder(path) => {
            let name = name_of(&path);
            changed(sftp.create_dir(path).await, name)
        }
        Ask::MakeFile(path) => {
            let name = name_of(&path);
            // Not every server says why it refuses to make it.
            if sftp.symlink_metadata(path.clone()).await.is_ok() {
                return Told::Changed(Err(format!("{name} exists already.")));
            }
            let new = OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE;
            changed(sftp.open_with_flags(path, new).await.map(drop), name)
        }
        Ask::Rename { from, to } => {
            // Some servers would replace it.
            if sftp.symlink_metadata(to.clone()).await.is_ok() {
                return Told::Changed(Err(format!("{} exists already.", name_of(&to))));
            }
            let name = name_of(&from);
            changed(sftp.rename(from, to).await, name)
        }
        _ => Told::Changed(Ok(())),
    }
}

/// The names in a folder with what the server says about each. Links are not followed.
async fn read(sftp: &Server, path: &RemotePath, room: &mut Room) -> Result<Vec<(RemotePath, Metadata)>, Error> {
    let handle = sftp.folders.opendir(path.clone()).await?.handle;
    let mut all = Vec::new();
    let result = loop {
        match sftp.folders.readdir(handle.clone()).await {
            Ok(name) => {
                if let Err(e) = room.take(path, &name) {
                    break Err(e);
                }
                // A name cannot have a slash. One that does would point to somewhere else.
                let real = name.files.into_iter().filter(|f| {
                    let name = f.filename.as_bytes();
                    !matches!(name, b"" | b"." | b"..") && !name.contains(&b'/')
                });
                all.extend(real.map(|mut f| {
                    if let Some((user, group)) = owner(&f.longname) {
                        (f.attrs.user, f.attrs.group) = (Some(user), Some(group));
                    }
                    (path.join(&f.filename), f.attrs)
                }));
            }
            Err(Error::Status(s)) if s.status_code == StatusCode::Eof => break Ok(all),
            Err(e) => break Err(e),
        }
    };
    let _ = sftp.folders.close(handle).await;
    result
}

/// The user and group in a line like that of "ls -l", which is the only place with their names.
fn owner(line: &str) -> Option<(String, String)> {
    let parts: Vec<_> = line.split_whitespace().take(5).collect();
    let [mode, links, user, group, size] = parts[..] else { return None };
    let number = |s: &str| s.parse::<u64>().is_ok();
    // A name with a space in it would shift the rest.
    let good = mode.len() >= 10 && (number(links) || links == "?") && number(size);
    good.then(|| (shown(user.as_bytes()), shown(group.as_bytes())))
}

fn owner_text(m: &Metadata) -> String {
    let name = |name: &Option<String>, id: Option<u32>| name.clone().or(id.map(|id| id.to_string()));
    match (name(&m.user, m.uid), name(&m.group, m.gid)) {
        (Some(user), Some(group)) => format!("{user}:{group}"),
        (user, group) => user.or(group).unwrap_or_default(),
    }
}

/// Such as "drwxr-xr-x".
fn permission_text(m: &Metadata) -> String {
    let Some(p) = m.permissions else { return String::new() };
    let mut text = String::from(match p & 0o170000 {
        0o040000 => 'd',
        0o120000 => 'l',
        0o020000 => 'c',
        0o060000 => 'b',
        0o010000 => 'p',
        0o140000 => 's',
        _ => '-',
    });
    for (shift, special, mark) in [(6, 0o4000, 's'), (3, 0o2000, 's'), (0, 0o1000, 't')] {
        let bits = p >> shift;
        text.push(if bits & 4 != 0 { 'r' } else { '-' });
        text.push(if bits & 2 != 0 { 'w' } else { '-' });
        text.push(match (p & special != 0, bits & 1 != 0) {
            (true, true) => mark,
            (true, false) => mark.to_ascii_uppercase(),
            (false, true) => 'x',
            (false, false) => '-',
        });
    }
    text
}

fn stamp(m: &Metadata) -> Stamp {
    Stamp { size: m.len(), modified: m.mtime }
}

fn kind(m: &Metadata) -> Kind {
    // Not every server says what it is.
    if m.is_dir() {
        Kind::Folder
    } else if m.is_regular() || m.permissions.is_none_or(|p| p & 0o170000 == 0) {
        Kind::File
    } else {
        Kind::Other
    }
}

async fn list(sftp: &Arc<Server>, path: RemotePath, stop: Arc<AtomicBool>) -> Result<Listing, Error> {
    let path = sftp.canonicalize(if path.is_empty() { RemotePath::from(".") } else { path }).await?;
    let mut entries = Vec::new();
    let mut links = JoinSet::new();
    for (path, m) in read(sftp, &path, &mut Room { stop: stop.clone(), ..Room::new() }).await? {
        // Asking about each takes time. Nobody looks at more than this.
        if m.is_symlink() && links.len() < 10_000 {
            let (sftp, target) = (sftp.clone(), path.clone());
            links.spawn(async move { (target.clone(), sftp.metadata(target).await) });
        }
        let link = m.is_symlink();
        let kind = if link { Kind::Other } else { kind(&m) };
        entries.push(Entry {
            name: name_of(&path),
            path,
            kind,
            link,
            broken: false,
            size: m.len(),
            modified: m.mtime,
            created: None,
            mode: m.permissions,
            permissions: permission_text(&m),
            owner: owner_text(&m),
        });
    }
    let mut targets = HashMap::new();
    while let Some(target) = links.join_next().await {
        if stop.load(Ordering::Relaxed) {
            return Err(Error::Limited("Stopped.".into()));
        }
        if let Ok((path, result)) = target {
            targets.insert(path, result);
        }
    }
    for e in entries.iter_mut().filter(|e| e.link) {
        match targets.get(&e.path) {
            Some(Ok(m)) => (e.kind, e.size, e.modified) = (kind(m), m.len(), m.mtime),
            // It may lead to something this user cannot see.
            Some(Err(Error::Status(s))) => e.broken = s.status_code != StatusCode::PermissionDenied,
            _ => {}
        }
    }
    Ok(Listing { path, entries, read: Instant::now() })
}

/// Prints when each thing in the current folder was made and changed, with GNU's tools or BSD's.
/// Both write seconds since 1970.
const TIMES: &str = r#"
if stat -c %W . >/dev/null 2>&1
then exec find . -maxdepth 1 -exec stat -c "%W %Y %n" {} + 2>/dev/null
else exec find . -maxdepth 1 -exec stat -f "%B %m %N" {} + 2>/dev/null
fi
"#;

/// Asks a shell on the server. Nothing when it has none that can tell.
async fn times(handle: &Handle<Client>, path: &RemotePath, given_up: oneshot::Receiver<()>) -> Option<Vec<Times>> {
    let mut channel = handle.channel_open_session().await.ok()?;
    let times = tokio::select! {
        times = ask_times(&mut channel, path) => times,
        // A large folder on a slow server is no reason not to ask about others.
        () = tokio::time::sleep(Duration::from_secs(20)) => Some(Vec::new()),
        _ = given_up => Some(Vec::new()),
    };
    let _ = channel.close().await;
    times
}

async fn ask_times(channel: &mut Channel<client::Msg>, path: &RemotePath) -> Option<Vec<Times>> {
    // The path is not part of the command, where the user's own shell could read more into it. This
    // one is known to take everything between single quotes as it is.
    channel.exec(true, "sh").await.ok()?;
    let mut script = b"cd '".to_vec();
    script.extend(path.as_bytes().iter().flat_map(|b| if *b == b'\'' { b"'\\''".to_vec() } else { vec![*b] }));
    script.extend(b"' || exit 3");
    script.extend(TIMES.as_bytes());
    channel.data_bytes(script).await.ok()?;
    channel.eof().await.ok()?;
    let (mut text, mut status) = (Vec::new(), None);
    while let Some(message) = channel.wait().await {
        match message {
            ChannelMsg::Data { data } if text.len() + data.len() <= 64 * 1024 * 1024 => text.extend_from_slice(&data),
            ChannelMsg::Data { .. } | ChannelMsg::Failure => break,
            ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
            _ => {}
        }
    }
    let times = read_times(&text);
    // This folder may be the only one the shell cannot see.
    (!times.is_empty() || status == Some(3)).then_some(times)
}

fn read_times(text: &[u8]) -> Vec<Times> {
    // Zero and less stand for unknown.
    let time = |part: &[u8]| std::str::from_utf8(part).ok()?.parse::<i64>().ok();
    let known = |time: i64| u32::try_from(time).ok().filter(|time| *time > 0);
    let read = |line: &[u8]| {
        let mut parts = line.splitn(3, |b| *b == b' ');
        let (created, modified, name) = (time(parts.next()?)?, time(parts.next()?)?, parts.next()?);
        let name = name.strip_prefix(b"./").unwrap_or(name).to_vec();
        Some(Times { name, created: known(created), modified: known(modified) })
    };
    text.split(|b| *b == b'\n').filter_map(read).collect()
}

/// Something to make, in order.
enum Step<From, To> {
    Folder(To),
    File { from: From, to: To, size: u64, modified: Option<u32> },
}

/// More than this is a mistake, or a server that never stops listing.
const MOST_STEPS: usize = if cfg!(test) { 2_000 } else { 1_000_000 };

const TOO_MANY: &str = "There are too many files.";

/// In bytes. Linux allows 4096.
const LONGEST_PATH: usize = 32 * 1024;

const TOO_LONG: &str = "The path is too long.";
const REPLACED: &str = "It was replaced by something else meanwhile.";

/// Removes an unfinished file, also when the program gives up in the middle.
struct Part(Option<PathBuf>);

impl Drop for Part {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// How many files of one job are copied at the same time.
static AT_ONCE: AtomicUsize = AtomicUsize::new(8);
/// More would mostly take memory.
pub const MOST_AT_ONCE: u32 = 32;

/// Sets how many files of one job are copied at the same time. Jobs that are under way follow.
pub fn copy_at_once(files: u32) {
    AT_ONCE.store(files.clamp(1, MOST_AT_ONCE) as usize, Ordering::Relaxed);
}

const INCOMPLETE: &str = "The file on the server is incomplete.";

/// One job at work.
struct Copy {
    sftp: Arc<Server>,
    id: u64,
    replace: Option<bool>,
    asked: Places,
    progress: Progress,
}

impl Copy {
    /// Whether the user agreed to replace this file.
    fn may_replace(&self, place: &[u8]) -> bool {
        self.replace == Some(true) && self.asked.contains(place)
    }

    /// Asks about files that are in the way, also ones that came after the last answer.
    fn check(&self, clashes: Vec<(String, Vec<u8>)>) -> Result<(), Halt> {
        let new: Vec<_> = clashes.into_iter().filter(|(_, place)| !self.may_replace(place)).collect();
        if new.is_empty() || self.replace == Some(false) {
            return Ok(());
        }
        let (names, places): (Vec<_>, Vec<_>) = new.into_iter().unzip();
        Err(Halt::Exists(names, self.asked.iter().cloned().chain(places).collect()))
    }

    /// Returns how many things were left out.
    async fn run(&self, what: What) -> Result<usize, Halt> {
        match what {
            What::Upload { from, to } => self.upload(from, to).await,
            What::Download { from, to } => self.download(from, to).await,
            What::Delete(paths) => self.delete(paths).await.map(|()| 0),
            What::Permissions(paths, change) => self.permissions(paths, change).await.map(|()| 0),
        }
    }

    /// Copies several files at once. For small ones most of the time goes into waiting for the
    /// server. When one fails or the user stops the job, the others tidy up before this returns.
    async fn each<'a, T, W>(&self, files: impl IntoIterator<Item = T>, work: impl Fn(&'a Copy, T) -> W, with: (&'a Copy, watch::Sender<bool>)) -> Result<(), Halt>
    where
        W: Future<Output = Result<(), Halt>>,
    {
        let (copy, halt) = with;
        let (mut files, mut busy) = (files.into_iter(), FuturesUnordered::new());
        let mut stop = self.progress.stop.clone();
        let mut result = Ok(());
        loop {
            while result.is_ok()
                && busy.len() < AT_ONCE.load(Ordering::Relaxed)
                && let Some(file) = files.next()
            {
                busy.push(work(copy, file));
            }
            tokio::select! {
                biased;
                _ = stop.wait_for(|stop| *stop), if result.is_ok() => {
                    result = Err(Halt::Stopped);
                    halt.send_replace(true);
                }
                done = busy.next() => match done {
                    None => return result,
                    Some(Ok(())) => {}
                    Some(Err(e)) => {
                        halt.send_replace(true);
                        result = Err(match (result, e) {
                            (Ok(()) | Err(Halt::Stopped), e) => e,
                            // Worth knowing for every file.
                            (Err(Halt::Failed(first)), Halt::Failed(why)) if why.contains(INCOMPLETE) => Halt::Failed(format!("{first} {why}")),
                            (Err(first), _) => first,
                        });
                    }
                }
            }
        }
    }

    /// The same job, with a stop of its own for [`Copy::each`].
    fn part(&self) -> (Copy, watch::Sender<bool>) {
        let (halt, stop) = watch::channel(false);
        let progress = Progress { stop, ..self.progress.clone() };
        (Copy { sftp: self.sftp.clone(), id: self.id, replace: self.replace, asked: self.asked.clone(), progress }, halt)
    }

    // --- Deleting

    /// Deletes files, links, and folders with everything in them. Never what a link leads to.
    async fn delete(&self, paths: Vec<RemotePath>) -> Result<(), Halt> {
        let count = |n: usize| self.progress.total.store(n as u64, Ordering::Relaxed);
        let (mut files, mut folders, mut room) = (VecDeque::new(), Vec::new(), Room::new());
        for path in paths {
            let name = name_of(&path);
            let look = async {
                if !self.sftp.symlink_metadata(path.clone()).await?.is_dir() {
                    files.push_back(path);
                    return Ok(());
                }
                let mut at = folders.len();
                folders.push(path);
                while at < folders.len() {
                    for (path, m) in read(&self.sftp, &folders[at], &mut room).await? {
                        if m.is_dir() { folders.push(path) } else { files.push_back(path) }
                    }
                    at += 1;
                    count(files.len() + folders.len());
                }
                Ok(())
            };
            about(name, self.progress.or_stop(look).await)?;
        }
        count(files.len() + folders.len());
        // Waiting for the answer to each would take long when the server is far away.
        let mut asked = JoinSet::new();
        let count = |answer: Result<(String, Result<(), Error>), tokio::task::JoinError>| {
            let (name, result) = answer.map_err(io::Error::from)?;
            about(name, result.map_err(Halt::from))?;
            self.progress.add(1);
            Ok(())
        };
        let result = loop {
            while asked.len() < 16
                && let Some(path) = files.pop_front()
            {
                let sftp = self.sftp.clone();
                asked.spawn(async move { (name_of(&path), sftp.remove_file(path).await) });
            }
            match self.progress.or_stop(async { Ok(asked.join_next().await) }).await {
                Ok(Some(answer)) => {
                    if let Err(e) = count(answer) {
                        break Err(e);
                    }
                }
                Ok(None) => break Ok(()),
                Err(e) => break Err(e),
            }
        };
        if result.is_err() {
            // The server still does what it was asked before, so that counts too.
            let rest = async {
                while let Some(answer) = asked.join_next().await {
                    let _ = count(answer);
                }
            };
            let _ = tokio::time::timeout(Duration::from_secs(5), rest).await;
            return result;
        }
        // The innermost ones were found last.
        for folder in folders.into_iter().rev() {
            let name = name_of(&folder);
            about(name, self.progress.or_stop(async { Ok(self.sftp.remove_dir(folder).await?) }).await)?;
            self.progress.add(1);
        }
        Ok(())
    }

    // --- Permissions

    /// Goes on after what the server refuses, and tells about it at the end. Links are left alone.
    async fn permissions(&self, paths: Vec<RemotePath>, change: Change) -> Result<(), Halt> {
        let set = |path: RemotePath, mode: u32| {
            let sftp = self.sftp.clone();
            async move { (name_of(&path), sftp.set_mode(path, mode).await) }
        };
        let mut refused = (0, String::new());
        // Without a connection there is no point in going on.
        let mut check = |(name, result): (String, Result<(), Error>)| match result {
            Err(e) if matches!(&e, Error::Status(_)) || matches!(&e, Error::Limited(why) if why == REPLACED) => {
                refused.0 += 1;
                if refused.1.is_empty() {
                    refused.1 = format!("{name}: {}", say(&e));
                }
                Ok(())
            }
            result => about(name, result.map_err(Halt::from)),
        };
        let count = |n: u64| self.progress.total.fetch_add(n, Ordering::Relaxed);
        // What can be changed in any order, and folders that can only be changed after what is in
        // them, because this user has no way in afterwards.
        let (mut todo, mut last) = (VecDeque::new(), Vec::new());
        let (mut folders, mut room) = (VecDeque::new(), Room::new());
        let mut asked = JoinSet::new();
        let look = async {
            let mut found = Vec::new();
            for path in paths {
                let look = async {
                    let place = self.sftp.place(&path).await?;
                    Ok((place.clone(), self.sftp.symlink_metadata(place).await?))
                };
                match look.await {
                    Ok(one) => found.push(one),
                    Err(e) => check((name_of(&path), Err(e)))?,
                }
            }
            let mut inside = false;
            loop {
                for (path, m) in found {
                    if m.is_symlink() {
                        continue;
                    }
                    let (old, folder) = (m.permissions.map(|p| p & 0o7777), m.is_dir());
                    let new = change.mode(old.unwrap_or(0), folder, inside);
                    // Not every server tells what they are.
                    let changes = old != Some(new) && (old.is_some() || new != 0);
                    if changes {
                        count(1);
                    }
                    if !folder || change.scope == Scope::Chosen {
                        if changes {
                            todo.push_back((path, new));
                        }
                        continue;
                    }
                    let old = old.unwrap_or(0o700);
                    // Lets this user in first, where that is what is asked for.
                    if changes && new & 0o700 & !old != 0 {
                        // When it is refused, so is the change itself, which tells about it.
                        let _ = set(path.clone(), old | new & 0o700).await;
                    }
                    if changes {
                        if new & 0o500 == 0o500 { todo.push_back((path.clone(), new)) } else { last.push((path.clone(), new)) }
                    }
                    folders.push_back(path);
                }
                inside = true;
                let Some(folder) = folders.pop_front() else { break Ok(()) };
                let inside = async {
                    let found = read(&self.sftp, &folder, &mut room).await?;
                    self.sftp.still_there(&folder).await?;
                    Ok(found)
                };
                found = match inside.await {
                    Ok(found) => found,
                    Err(e) => {
                        check((name_of(&folder), Err(e)))?;
                        Vec::new()
                    }
                };
            }
        };
        self.progress.or_stop(look).await?;
        let work = async {
            loop {
                while asked.len() < 16
                    && let Some((path, mode)) = todo.pop_front()
                {
                    asked.spawn(set(path, mode));
                }
                let Some(answer) = asked.join_next().await else { break };
                check(answer.map_err(io::Error::from)?)?;
                self.progress.add(1);
            }
            // The innermost ones were found last.
            for (path, mode) in last.into_iter().rev() {
                check(set(path, mode).await)?;
                self.progress.add(1);
            }
            Ok(())
        };
        self.progress.or_stop(work).await?;
        match refused {
            (0, _) => Ok(()),
            (1, why) => Err(Halt::Failed(why)),
            (n, why) => Err(Halt::Failed(format!("{n} could not be changed. {why}"))),
        }
    }

    // --- For an editor

    async fn edit(&self, ask: Ask) -> Told {
        match ask {
            Ask::Fetch { path, to, ticket } => Told::Fetched { ticket, result: self.fetch(&path, &to).await.map_err(Halt::text) },
            Ask::Save { from, to, expected, ticket } => {
                Told::Saved { ticket, result: self.save(&from, &to, expected).await.map_err(Halt::text) }
            }
            _ => Told::Changed(Ok(())),
        }
    }

    async fn fetch(&self, path: &RemotePath, to: &Path) -> Result<Stamp, Halt> {
        let m = self.sftp.metadata(path.clone()).await?;
        if kind(&m) != Kind::File {
            return Err(Halt::Failed("This is not a file.".into()));
        }
        self.progress.total.store(m.len(), Ordering::Relaxed);
        self.progress.or_stop(self.download_file(path, to)).await?;
        Ok(stamp(&m))
    }

    async fn save(&self, from: &Path, to: &RemotePath, expected: Option<Stamp>) -> Result<Saved, Halt> {
        let old = match self.sftp.metadata(to.clone()).await {
            Ok(m) => Some(m),
            Err(Error::Status(s)) if s.status_code == StatusCode::NoSuchFile => None,
            Err(e) => return Err(e.into()),
        };
        let now = old.as_ref().map(stamp);
        if now != expected {
            return Ok(Saved::Changed(now));
        }
        self.progress.total.store(tokio::fs::metadata(from).await?.len(), Ordering::Relaxed);
        self.upload_file(from, to, old.as_ref()).await?;
        Ok(Saved::Done(stamp(&self.sftp.metadata(to.clone()).await?)))
    }

    // --- To the server

    async fn upload(&self, from: PathBuf, to: RemotePath) -> Result<usize, Halt> {
        let (steps, left_out) = self
            .progress
            .or_stop(async { tokio::task::spawn_blocking(move || local_steps(from, to)).await.map_err(io::Error::from)? })
            .await?;
        self.progress.total.store(total(&steps), Ordering::Relaxed);
        let there = self.progress.or_stop(self.there(&steps)).await?;
        let clash = |step: &Step<PathBuf, RemotePath>| match step {
            Step::File { to, .. } => there.get(to).map(|_| (name_of(to), to.as_bytes().to_vec())),
            Step::Folder(_) => None,
        };
        self.check(steps.iter().filter_map(clash).collect())?;
        let mut files = Vec::new();
        for step in &steps {
            match step {
                Step::Folder(path) if there.contains_key(path) => {}
                Step::Folder(path) => {
                    let made = self.progress.or_stop(async { Ok(self.sftp.create_dir(path.clone()).await?) }).await;
                    about(name_of(path), made)?;
                }
                Step::File { to, size, .. } if self.replace == Some(false) && there.contains_key(to) => self.progress.skip(*size),
                Step::File { from, to, .. } => files.push((from, to)),
            }
        }
        let (copy, halt) = self.part();
        let there = &there;
        self.each(files, |copy, (from, to)| async move { about(name_of(to), copy.upload_file(from, to, there.get(to)).await) }, (&copy, halt)).await?;
        Ok(left_out)
    }

    /// Which of the things to make are on the server already.
    async fn there(&self, steps: &[Step<PathBuf, RemotePath>]) -> Result<HashMap<RemotePath, Metadata>, Halt> {
        let (mut there, mut room) = (HashMap::new(), Room::new());
        // What is in the folders that exist.
        let mut inside: HashMap<RemotePath, Metadata> = HashMap::new();
        for (i, step) in steps.iter().enumerate() {
            let (Step::Folder(path) | Step::File { to: path, .. }) = step;
            // Only the first is outside the folders to make.
            let found = match inside.remove(path) {
                Some(m) if !m.is_symlink() => Some(m),
                None if i > 0 => None,
                _ => match self.sftp.metadata(path.clone()).await {
                    Ok(m) => Some(m),
                    // Also a link that leads nowhere. Writing through it could make a file elsewhere.
                    Err(Error::Status(s)) if s.status_code == StatusCode::NoSuchFile => {
                        if self.sftp.symlink_metadata(path.clone()).await.is_ok() {
                            return Err(Halt::Failed(format!("{} is a broken link on the server.", name_of(path))));
                        }
                        None
                    }
                    Err(e) => return Err(e.into()),
                },
            };
            let Some(found) = found else { continue };
            let folder = matches!(step, Step::Folder(_));
            if folder != found.is_dir() {
                let what = if folder { "a file" } else { "a folder" };
                return Err(Halt::Failed(format!("{} is {what} on the server.", name_of(path))));
            }
            if folder {
                inside.extend(read(&self.sftp, path, &mut room).await?);
            }
            there.insert(path.clone(), found);
        }
        Ok(there)
    }

    async fn upload_file(&self, from: &Path, to: &RemotePath, old: Option<&Metadata>) -> Result<(), Halt> {
        // Through a link, so that the link stays.
        let to = match old {
            Some(_) => &self.sftp.canonicalize(to.clone()).await?,
            None => to,
        };
        let source = tokio::fs::File::open(from).await?;
        let times = source.metadata().await?.modified().ok().and_then(seconds);
        // Written beside it first, so that a half copy never takes the place of a good file.
        let mut part = to.clone();
        part.push_str(format!(".{}.part", self.id));
        let new = OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE;
        let mut beside = self.sftp.open_with_flags(part.clone(), new).await.ok();
        if let (Some(file), Some(old)) = (&beside, old) {
            let same = FileAttributes { uid: old.uid, gid: old.gid, permissions: old.permissions, ..FileAttributes::empty() };
            // It would end up with another owner, so the old file has to be written into.
            if file.set_metadata(same).await.is_err() {
                beside = None;
                let _ = self.sftp.remove_file(part.clone()).await;
            }
        }
        let (file, written) = match beside {
            Some(file) => (file, &part),
            None => {
                let flags = if old.is_some() { OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE } else { new };
                (self.sftp.open_with_flags(to.clone(), flags).await?, to)
            }
        };
        let copied = self.progress.or_stop(self.send(source, file)).await;
        let result = match copied {
            Ok(()) => {
                if times.is_some() {
                    let times = FileAttributes { atime: times, mtime: times, ..FileAttributes::empty() };
                    let _ = self.sftp.set_metadata(written.clone(), times).await;
                }
                if written == to { Ok(()) } else { self.put_in_place(&part, to, old.is_some()).await }
            }
            Err(e) => Err(e),
        };
        match result {
            Err(e) if written == to && old.is_some() => Err(match e {
                Halt::Failed(why) => Halt::Failed(format!("{why} {INCOMPLETE}")),
                _ => Halt::Failed(format!("Stopped. {INCOMPLETE}")),
            }),
            Err(e) => {
                let _ = tokio::time::timeout(Duration::from_secs(10), self.sftp.remove_file(written.clone())).await;
                Err(e)
            }
            Ok(()) => Ok(()),
        }
    }

    async fn put_in_place(&self, part: &RemotePath, to: &RemotePath, replace: bool) -> Result<(), Halt> {
        if replace {
            if self.sftp.posix_rename(part.clone(), to.clone()).await? {
                return Ok(());
            }
            self.sftp.remove_file(to.clone()).await?;
        }
        Ok(self.sftp.rename(part.clone(), to.clone()).await?)
    }

    async fn send(&self, mut from: tokio::fs::File, mut to: russh_sftp::client::fs::File) -> Result<(), Halt> {
        loop {
            let mut buffer = self.progress.buffer();
            let n = from.read(&mut buffer).await?;
            if n == 0 {
                // Waits until the server has all of it.
                return Ok(to.shutdown().await?);
            }
            to.write_all(&buffer[..n]).await?;
            self.progress.copied(n).await;
        }
    }

    // --- To this PC

    async fn download(&self, from: RemotePath, to: PathBuf) -> Result<usize, Halt> {
        let (steps, left_out) = self.progress.or_stop(self.sftp.steps(from, to)).await?;
        self.progress.total.store(total(&steps), Ordering::Relaxed);
        let mut clashes = Vec::new();
        for step in &steps {
            match step {
                Step::Folder(path) if path.exists() && !path.is_dir() => {
                    return Err(Halt::Failed(format!("{} is a file on this PC.", file_name(path))));
                }
                Step::File { to, .. } if to.is_dir() => {
                    return Err(Halt::Failed(format!("{} is a folder on this PC.", file_name(to))));
                }
                Step::File { to, .. } if to.exists() => clashes.push((file_name(to), place(to))),
                _ => {}
            }
        }
        self.check(clashes)?;
        let mut files = Vec::new();
        for step in &steps {
            match step {
                Step::Folder(path) => about(file_name(path), tokio::fs::create_dir_all(path).await.map_err(Halt::from))?,
                Step::File { to, size, .. } if self.replace == Some(false) && to.exists() => self.progress.skip(*size),
                Step::File { from, to, .. } => files.push((from, to)),
            }
        }
        let (copy, halt) = self.part();
        self.each(files, |copy, (from, to)| async move { about(name_of(from), copy.progress.or_stop(copy.download_file(from, to)).await) }, (&copy, halt)).await?;
        Ok(left_out)
    }

    async fn download_file(&self, from: &RemotePath, to: &Path) -> Result<(), Halt> {
        let mut source = self.sftp.open(from.clone()).await?;
        let modified = source.metadata().await.ok().and_then(|m| m.mtime);
        let mut name = to.as_os_str().to_owned();
        name.push(format!(".{}.part", self.id));
        let path = PathBuf::from(name);
        // Goes away after the file is closed.
        let mut part = Part(None);
        let mut file = tokio::fs::File::create_new(&path).await?;
        part.0 = Some(path.clone());
        loop {
            let mut buffer = self.progress.buffer();
            let n = source.read(&mut buffer).await?;
            if n == 0 {
                break;
            }
            file.write_all(&buffer[..n]).await?;
            self.progress.copied(n).await;
        }
        file.flush().await?;
        let file = file.into_std().await;
        if let Some(modified) = modified {
            let _ = file.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(modified.into()));
        }
        drop(file);
        if to.exists() && !self.may_replace(&place(to)) {
            return Err(Halt::Failed("It was made by something else meanwhile.".into()));
        }
        tokio::fs::rename(&path, to).await?;
        part.0 = None;
        Ok(())
    }
}

fn place(path: &Path) -> Vec<u8> {
    path.as_os_str().as_encoded_bytes().to_vec()
}

fn file_name(path: &Path) -> String {
    shown(path.file_name().unwrap_or_default().to_string_lossy().as_bytes())
}

fn total<F, T>(steps: &[Step<F, T>]) -> u64 {
    steps.iter().map(|s| if let Step::File { size, .. } = s { *size } else { 0 }).sum()
}

fn seconds(time: std::time::SystemTime) -> Option<u32> {
    time.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs().try_into().ok()
}

/// The names used in one folder of this PC.
#[derive(Default)]
struct Names {
    taken: HashSet<String>,
    /// The next number to try for a name. Starting over each time would take forever when a server
    /// lists the same name again and again.
    next: HashMap<String, u32>,
}

impl Names {
    /// The name, or one with a number if it is taken.
    fn free(&mut self, name: &str) -> String {
        let lower = name.to_lowercase();
        if self.taken.insert(lower.clone()) {
            return name.to_owned();
        }
        let (stem, dot, end) = match name.rsplit_once('.') {
            Some((stem, end)) if !stem.is_empty() => (stem, ".", end),
            _ => (name, "", ""),
        };
        let next = self.next.entry(lower).or_insert(2);
        loop {
            let name = format!("{stem} ({next}){dot}{end}");
            *next += 1;
            if self.taken.insert(name.to_lowercase()) {
                return name;
            }
        }
    }
}

/// Everything in a file or folder of this PC, each folder before what is in it.
fn local_steps(from: PathBuf, to: RemotePath) -> Result<(Vec<Step<PathBuf, RemotePath>>, usize), Halt> {
    let m = std::fs::metadata(&from)?;
    if !m.is_dir() {
        return Ok((vec![Step::File { from, to, size: m.len(), modified: None }], 0));
    }
    let mut steps = vec![Step::Folder(to.clone())];
    let mut left_out = 0;
    let mut folders = vec![(from, to)];
    while let Some((from, to)) = folders.pop() {
        for entry in about(file_name(&from), std::fs::read_dir(&from).map_err(Halt::from))? {
            let entry = entry?;
            let (path, link) = (entry.path(), entry.file_type()?.is_symlink());
            let to = to.join(entry.file_name().to_string_lossy().as_bytes());
            match std::fs::metadata(&path) {
                Ok(m) if m.is_dir() && !link => {
                    steps.push(Step::Folder(to.clone()));
                    folders.push((path, to));
                }
                Ok(m) if m.is_file() => steps.push(Step::File { from: path, to, size: m.len(), modified: None }),
                Err(e) if !link => return about(file_name(&path), Err(e.into())),
                _ => left_out += 1,
            }
            if steps.len() > MOST_STEPS {
                return Err(Halt::Failed(TOO_MANY.into()));
            }
        }
    }
    Ok((steps, left_out))
}

#[cfg(test)]
mod tests;

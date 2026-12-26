//! Browsing and copying files over a connection that is already open.
//!
//! The window sends [`Ask`] messages and gets [`Told`] back. Copying happens one job at a time,
//! while folders can still be opened. Nothing that exists is replaced without being told to.

use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use russh::{ChannelMsg, client::Handle};
use russh_sftp::{
    client::{Config, SftpSession, error::Error, fs::Metadata},
    protocol::{FileAttributes, OpenFlags, SftpString, StatusCode},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{mpsc, watch},
    task::JoinSet,
};

use super::{Client, clean};

/// A path on the server. It can hold any bytes, not only text.
pub type RemotePath = SftpString;

#[derive(Debug)]
pub enum Ask {
    /// Shows a folder. An empty path is the user's own. The number comes back with the answer.
    List { path: RemotePath, ticket: u64 },
    MakeFolder(RemotePath),
    /// Does nothing when the new name is taken.
    Rename { from: RemotePath, to: RemotePath },
    /// Folders with everything in them.
    Delete(Vec<RemotePath>),
    /// Copies files and folders into a folder on the server.
    Upload { from: Vec<PathBuf>, to: RemotePath },
    /// Copies files and folders into a folder on this PC.
    Download { from: Vec<RemotePath>, to: PathBuf },
    /// What to do about files that exist, for a job in [`State::Exists`].
    Decide { id: u64, replace: bool },
    Stop(u64),
    /// Forgets the jobs that ended.
    Clear,
}

#[derive(Debug)]
pub enum Told {
    Listed { ticket: u64, result: Result<Listing, String> },
    /// A change on the server was made, or not.
    Changed(Result<(), String>),
    Jobs(Vec<Job>),
    /// The server has no file access. Nothing comes after this.
    Refused(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listing {
    pub path: RemotePath,
    pub entries: Vec<Entry>,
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
    pub size: u64,
    /// Seconds since 1970.
    pub modified: Option<u32>,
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

/// One file or folder being copied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Job {
    pub id: u64,
    pub name: String,
    pub upload: bool,
    /// Bytes. The total is only known once it runs.
    pub done: u64,
    pub total: u64,
    pub state: State,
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

/// Text from the server without anything that could make it look like something else.
pub fn shown(name: &[u8]) -> String {
    String::from_utf8_lossy(name)
        .chars()
        .map(|c| match c {
            c if c.is_control() => char::REPLACEMENT_CHARACTER,
            '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => char::REPLACEMENT_CHARACTER,
            c => c,
        })
        .collect()
}

fn last(path: &[u8]) -> &[u8] {
    let path = path.strip_suffix(b"/").unwrap_or(path);
    path.rsplit(|b| *b == b'/').next().unwrap_or(path)
}

/// The name at the end of a path, safe to show.
pub fn name_of(path: &RemotePath) -> String {
    shown(last(path.as_bytes()))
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
        .map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c })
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
    Exists(Vec<String>),
    Failed(String),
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

async fn open(handle: &Handle<Client>) -> Result<SftpSession, String> {
    const REFUSED: &str = "This server does not offer files over SSH (SFTP).";
    let mut channel = handle.channel_open_session().await.map_err(|_| "The server refused another session on this connection.")?;
    channel.request_subsystem(true, "sftp").await.map_err(|_| REFUSED)?;
    loop {
        match channel.wait().await {
            Some(ChannelMsg::Success) => break,
            Some(ChannelMsg::WindowAdjusted { .. }) => {}
            _ => return Err(REFUSED.into()),
        }
    }
    // The answers to a slow connection's queue of requests can take long. A dead connection is
    // noticed elsewhere, and every job can be stopped.
    let config = Config { request_timeout_secs: 300, max_concurrent_reads: 8, ..Default::default() };
    SftpSession::new_with_config(channel.into_stream(), config).await.map_err(|_| REFUSED.into())
}

#[derive(Clone, Debug)]
enum What {
    Upload { from: PathBuf, to: RemotePath },
    Download { from: RemotePath, to: PathBuf },
}

struct Work {
    job: Job,
    what: What,
    replace: Option<bool>,
}

/// What a running job and the desk share.
#[derive(Clone)]
struct Progress {
    done: Arc<AtomicU64>,
    total: Arc<AtomicU64>,
    stop: watch::Receiver<bool>,
}

impl Progress {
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
}

struct Running {
    id: u64,
    progress: Progress,
    stop: watch::Sender<bool>,
}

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
    let mut work: Vec<Work> = Vec::new();
    let mut next_id = 0;
    let mut running: Option<Running> = None;
    // Both end with this function.
    let mut jobs = JoinSet::new();
    let mut small = JoinSet::new();
    let mut tick = tokio::time::interval(Duration::from_millis(200));
    loop {
        let mut news = true;
        tokio::select! {
            ask = desk.asks.recv() => {
                let Some(ask) = ask else {
                    // Leaves no unfinished file on the server.
                    if let Some(r) = &running {
                        let _ = r.stop.send(true);
                        let _ = tokio::time::timeout(Duration::from_secs(10), jobs.join_next()).await;
                    }
                    return;
                };
                match ask {
                    Ask::Upload { from, to } => for from in from {
                        let Some(name) = from.file_name().map(OsStr::to_string_lossy) else { continue };
                        let to = to.join(name.as_bytes());
                        next_id += 1;
                        work.push(Work::new(next_id, name.into(), What::Upload { from, to }));
                    },
                    Ask::Download { from, to } => for from in from {
                        next_id += 1;
                        let to = to.join(local_name(last(from.as_bytes())));
                        work.push(Work::new(next_id, name_of(&from), What::Download { from, to }));
                    },
                    Ask::Decide { id, replace } => for w in work.iter_mut().filter(|w| w.job.id == id) {
                        if let State::Exists(_) = w.job.state {
                            (w.job.state, w.replace) = (State::Waiting, Some(replace));
                        }
                    },
                    Ask::Stop(id) => {
                        if let Some(r) = running.as_ref().filter(|r| r.id == id) {
                            let _ = r.stop.send(true);
                        } else {
                            work.iter_mut().filter(|w| w.job.id == id && !w.job.state.ended()).for_each(|w| w.job.state = State::Stopped);
                        }
                    }
                    Ask::Clear => work.retain(|w| !w.job.state.ended()),
                    ask => {
                        news = false;
                        let (sftp, told) = (sftp.clone(), desk.told.clone());
                        small.spawn(async move { let _ = told.send(answer(&sftp, ask).await); });
                    }
                }
            }
            _ = alive.changed() => return,
            Some(ended) = jobs.join_next(), if !jobs.is_empty() => {
                if let (Some(r), Some(w)) = (&running, running.as_ref().and_then(|r| work.iter_mut().find(|w| w.job.id == r.id))) {
                    w.follow(&r.progress);
                    w.job.state = match ended {
                        Ok(Ok(left_out)) => State::Done { left_out },
                        Ok(Err(Halt::Exists(names))) => State::Exists(names),
                        Ok(Err(Halt::Stopped)) => State::Stopped,
                        Ok(Err(Halt::Failed(why))) => State::Failed(why),
                        Err(_) => State::Failed("An error inside the app.".into()),
                    };
                    if w.job.upload && w.job.state.ended() {
                        let _ = desk.told.send(Told::Changed(Ok(())));
                    }
                }
                running = None;
            }
            Some(_) = small.join_next(), if !small.is_empty() => news = false,
            _ = tick.tick(), if running.is_some() => {
                news = running.as_ref().is_some_and(|r| {
                    work.iter_mut().find(|w| w.job.id == r.id).is_some_and(|w| w.follow(&r.progress))
                });
            }
        }
        if running.is_none()
            && let Some(w) = work.iter_mut().find(|w| w.job.state == State::Waiting)
        {
            w.job.state = State::Running;
            let (stop, stopped) = watch::channel(false);
            let progress = Progress { done: Arc::default(), total: Arc::default(), stop: stopped };
            running = Some(Running { id: w.job.id, progress: progress.clone(), stop });
            let copy = Copy { sftp: sftp.clone(), id: w.job.id, replace: w.replace, progress };
            let what = w.what.clone();
            jobs.spawn(async move { copy.run(what).await });
        }
        if news && desk.told.send(Told::Jobs(work.iter().map(|w| w.job.clone()).collect())).is_err() {
            return;
        }
    }
}

impl Work {
    fn new(id: u64, name: String, what: What) -> Self {
        let upload = matches!(what, What::Upload { .. });
        Self { job: Job { id, name, upload, done: 0, total: 0, state: State::Waiting }, what, replace: None }
    }

    /// Whether there was anything new.
    fn follow(&mut self, progress: &Progress) -> bool {
        let now = (progress.done.load(Ordering::Relaxed), progress.total.load(Ordering::Relaxed));
        let old = std::mem::replace(&mut (self.job.done, self.job.total), now);
        (self.job.done, self.job.total) = now;
        old != now
    }
}

async fn answer(sftp: &Arc<SftpSession>, ask: Ask) -> Told {
    let changed = |result: Result<(), Error>, name: String| Told::Changed(result.map_err(|e| format!("{name}: {}", say(&e))));
    match ask {
        Ask::List { path, ticket } => {
            let name = shown(path.as_bytes());
            let result = list(sftp, path).await;
            Told::Listed { ticket, result: result.map_err(|e| format!("{name}: {}", say(&e)).trim_start_matches(": ").into()) }
        }
        Ask::MakeFolder(path) => {
            let name = name_of(&path);
            changed(sftp.create_dir(path).await, name)
        }
        Ask::Rename { from, to } => {
            // Some servers would replace it.
            if sftp.symlink_metadata(to.clone()).await.is_ok() {
                return Told::Changed(Err(format!("{} exists already.", name_of(&to))));
            }
            let name = name_of(&from);
            changed(sftp.rename(from, to).await, name)
        }
        Ask::Delete(paths) => {
            for path in paths {
                let name = name_of(&path);
                if let Err(e) = delete(sftp, path).await {
                    return changed(Err(e), name);
                }
            }
            Told::Changed(Ok(()))
        }
        _ => Told::Changed(Ok(())),
    }
}

/// The names in a folder with what the server says about each. Links are not followed.
async fn read(sftp: &SftpSession, path: &RemotePath) -> Result<Vec<(RemotePath, Metadata)>, Error> {
    let entries = sftp.read_dir(path.clone()).await?;
    // A name cannot have a slash. One that does would point to somewhere else.
    let real = entries.filter(|e| !e.file_name().is_empty() && !e.file_name().as_bytes().contains(&b'/'));
    Ok(real.map(|e| (e.path(), e.metadata())).collect())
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

async fn list(sftp: &Arc<SftpSession>, path: RemotePath) -> Result<Listing, Error> {
    let path = sftp.canonicalize(if path.is_empty() { RemotePath::from(".") } else { path }).await?;
    let mut entries = Vec::new();
    let mut links = JoinSet::new();
    for (path, m) in read(sftp, &path).await? {
        if m.is_symlink() {
            let (sftp, target) = (sftp.clone(), path.clone());
            links.spawn(async move { (target.clone(), sftp.metadata(target).await) });
        }
        let link = m.is_symlink();
        let kind = if link { Kind::Other } else { kind(&m) };
        entries.push(Entry { name: name_of(&path), path, kind, link, size: m.len(), modified: m.mtime });
    }
    let mut targets = HashMap::new();
    while let Some(target) = links.join_next().await {
        if let Ok((path, Ok(m))) = target {
            targets.insert(path, m);
        }
    }
    for e in entries.iter_mut().filter(|e| e.link) {
        if let Some(m) = targets.get(&e.path) {
            (e.kind, e.size, e.modified) = (kind(m), m.len(), m.mtime);
        }
    }
    Ok(Listing { path, entries })
}

/// Deletes a file, a link, or a folder with everything in it. Never what a link leads to.
async fn delete(sftp: &SftpSession, path: RemotePath) -> Result<(), Error> {
    if !sftp.symlink_metadata(path.clone()).await?.is_dir() {
        return sftp.remove_file(path).await;
    }
    let (mut folders, mut at) = (vec![path], 0);
    while at < folders.len() {
        for (path, m) in read(sftp, &folders[at]).await? {
            if m.is_dir() {
                folders.push(path);
            } else {
                sftp.remove_file(path).await?;
            }
        }
        at += 1;
    }
    // The innermost ones were found last.
    for folder in folders.into_iter().rev() {
        sftp.remove_dir(folder).await?;
    }
    Ok(())
}

/// Something to make, in order.
enum Step<From, To> {
    Folder(To),
    File { from: From, to: To, size: u64 },
}

/// More than this is a mistake, or a server that never stops listing.
const MOST_STEPS: usize = 1_000_000;

fn too_many() -> Halt {
    Halt::Failed("There are too many files.".into())
}

/// Removes an unfinished file, also when the program gives up in the middle.
struct Part(Option<PathBuf>);

impl Drop for Part {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// One job at work.
struct Copy {
    sftp: Arc<SftpSession>,
    id: u64,
    replace: Option<bool>,
    progress: Progress,
}

impl Copy {
    /// Returns how many things were left out.
    async fn run(&self, what: What) -> Result<usize, Halt> {
        match what {
            What::Upload { from, to } => self.upload(from, to).await,
            What::Download { from, to } => self.download(from, to).await,
        }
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
            Step::File { to, .. } => there.get(to).map(|_| name_of(to)),
            Step::Folder(_) => None,
        };
        let clashes: Vec<_> = steps.iter().filter_map(clash).collect();
        if self.replace.is_none() && !clashes.is_empty() {
            return Err(Halt::Exists(clashes));
        }
        for step in &steps {
            match step {
                Step::Folder(path) if there.contains_key(path) => {}
                Step::Folder(path) => {
                    let made = self.progress.or_stop(async { Ok(self.sftp.create_dir(path.clone()).await?) }).await;
                    about(name_of(path), made)?;
                }
                Step::File { to, size, .. } if self.replace == Some(false) && there.contains_key(to) => self.progress.add(*size),
                Step::File { from, to, .. } => about(name_of(to), self.upload_file(from, to, there.get(to)).await)?,
            }
        }
        Ok(left_out)
    }

    /// Which of the things to make are on the server already.
    async fn there(&self, steps: &[Step<PathBuf, RemotePath>]) -> Result<HashMap<RemotePath, Metadata>, Halt> {
        let mut there = HashMap::new();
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
                inside.extend(read(&self.sftp, path).await?);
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
                Halt::Failed(why) => Halt::Failed(format!("{why} The file on the server is incomplete.")),
                _ => Halt::Failed("Stopped. The file on the server is incomplete.".into()),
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
        let mut buffer = vec![0; 256 * 1024];
        loop {
            let n = from.read(&mut buffer).await?;
            if n == 0 {
                // Waits until the server has all of it.
                return Ok(to.shutdown().await?);
            }
            to.write_all(&buffer[..n]).await?;
            self.progress.add(n as u64);
        }
    }

    // --- To this PC

    async fn download(&self, from: RemotePath, to: PathBuf) -> Result<usize, Halt> {
        let (steps, left_out) = self.progress.or_stop(self.remote_steps(from, to)).await?;
        self.progress.total.store(total(&steps), Ordering::Relaxed);
        let mut clashes = Vec::new();
        for step in &steps {
            match step {
                Step::Folder(path) if path.exists() && !path.is_dir() => {
                    return Err(Halt::Failed(format!("{} is a file on this PC.", path.display())));
                }
                Step::File { to, .. } if to.is_dir() => {
                    return Err(Halt::Failed(format!("{} is a folder on this PC.", to.display())));
                }
                Step::File { to, .. } if to.exists() => clashes.push(file_name(to)),
                _ => {}
            }
        }
        if self.replace.is_none() && !clashes.is_empty() {
            return Err(Halt::Exists(clashes));
        }
        for step in &steps {
            match step {
                Step::Folder(path) => about(file_name(path), tokio::fs::create_dir_all(path).await.map_err(Halt::from))?,
                Step::File { to, size, .. } if self.replace == Some(false) && to.exists() => self.progress.add(*size),
                Step::File { from, to, .. } => about(name_of(from), self.progress.or_stop(self.download_file(from, to)).await)?,
            }
        }
        Ok(left_out)
    }

    async fn remote_steps(&self, from: RemotePath, to: PathBuf) -> Result<(Vec<Step<RemotePath, PathBuf>>, usize), Halt> {
        let m = self.sftp.metadata(from.clone()).await?;
        match kind(&m) {
            Kind::Folder => {}
            Kind::File => return Ok((vec![Step::File { from, to, size: m.len() }], 0)),
            Kind::Other => return Err(Halt::Failed("This is not a file.".into())),
        }
        let mut steps = vec![Step::Folder(to.clone())];
        let mut left_out = 0;
        let mut folders = vec![(from, to)];
        while let Some((from, to)) = folders.pop() {
            // Names that only differ in case are the same here.
            let mut taken = HashSet::new();
            for (path, m) in read(&self.sftp, &from).await? {
                let mut target = m.clone();
                if m.is_symlink() {
                    target = match self.sftp.metadata(path.clone()).await {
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
                let to = to.join(free_name(&local_name(last(path.as_bytes())), &mut taken));
                if what == Kind::Folder {
                    steps.push(Step::Folder(to.clone()));
                    folders.push((path, to));
                } else {
                    steps.push(Step::File { from: path, to, size: target.len() });
                }
                if steps.len() > MOST_STEPS {
                    return Err(too_many());
                }
            }
        }
        Ok((steps, left_out))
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
        let mut buffer = vec![0; 256 * 1024];
        loop {
            let n = source.read(&mut buffer).await?;
            if n == 0 {
                break;
            }
            file.write_all(&buffer[..n]).await?;
            self.progress.add(n as u64);
        }
        file.flush().await?;
        let file = file.into_std().await;
        if let Some(modified) = modified {
            let _ = file.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(modified.into()));
        }
        drop(file);
        if self.replace != Some(true) && to.exists() {
            return Err(Halt::Failed("It was made by something else meanwhile.".into()));
        }
        tokio::fs::rename(&path, to).await?;
        part.0 = None;
        Ok(())
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

fn total<F, T>(steps: &[Step<F, T>]) -> u64 {
    steps.iter().map(|s| if let Step::File { size, .. } = s { *size } else { 0 }).sum()
}

fn seconds(time: std::time::SystemTime) -> Option<u32> {
    time.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs().try_into().ok()
}

/// The name, or one with a number if it is taken.
fn free_name(name: &str, taken: &mut HashSet<String>) -> String {
    let (stem, dot, end) = match name.rsplit_once('.') {
        Some((stem, end)) if !stem.is_empty() => (stem, ".", end),
        _ => (name, "", ""),
    };
    let names = std::iter::once(name.to_owned()).chain((2..).map(|n| format!("{stem} ({n}){dot}{end}")));
    names.into_iter().find(|name| taken.insert(name.to_lowercase())).unwrap_or_default()
}

/// Everything in a file or folder of this PC, each folder before what is in it.
fn local_steps(from: PathBuf, to: RemotePath) -> Result<(Vec<Step<PathBuf, RemotePath>>, usize), Halt> {
    let m = std::fs::metadata(&from)?;
    if !m.is_dir() {
        return Ok((vec![Step::File { from, to, size: m.len() }], 0));
    }
    let mut steps = vec![Step::Folder(to.clone())];
    let mut left_out = 0;
    let mut folders = vec![(from, to)];
    while let Some((from, to)) = folders.pop() {
        for entry in about(from.display(), std::fs::read_dir(&from).map_err(Halt::from))? {
            let entry = entry?;
            let (path, link) = (entry.path(), entry.file_type()?.is_symlink());
            let to = to.join(entry.file_name().to_string_lossy().as_bytes());
            match std::fs::metadata(&path) {
                Ok(m) if m.is_dir() && !link => {
                    steps.push(Step::Folder(to.clone()));
                    folders.push((path, to));
                }
                Ok(m) if m.is_file() => steps.push(Step::File { from: path, to, size: m.len() }),
                Err(e) if !link => return about(path.display(), Err(e.into())),
                _ => left_out += 1,
            }
            if steps.len() > MOST_STEPS {
                return Err(too_many());
            }
        }
    }
    Ok((steps, left_out))
}

#[cfg(test)]
mod tests;

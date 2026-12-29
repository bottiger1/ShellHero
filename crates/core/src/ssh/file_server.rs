//! A small SFTP server over a folder of this PC, for the tests and the demo server only.

use std::{
    collections::HashMap,
    fs,
    io::{Read as _, Seek as _, SeekFrom, Write as _},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use russh_sftp::{
    protocol::{Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, Packet, SftpHandle, SftpString, Status, StatusCode, Version},
    server::{Handler, StatusReply},
};

#[derive(Clone, Default)]
pub struct Setup {
    pub root: PathBuf,
    /// Links by path, with where they lead.
    pub links: Vec<(&'static str, &'static str)>,
    /// Nothing new can be made in this folder, but its files can be written.
    pub fixed: &'static str,
    /// Names listed in "/odd", as a hostile server could.
    pub odd: Vec<&'static [u8]>,
    /// The folder "/odd" never ends.
    pub endless: bool,
    /// How long each read and write takes.
    pub slow: Duration,
    /// How long removing a file takes.
    pub slow_delete: Duration,
    /// Only files, no commands.
    #[allow(dead_code, reason = "the demo always has one")]
    pub no_shell: bool,
    pub posix_rename: bool,
    /// Permissions that were set, by path. This PC has no such thing.
    pub modes: Arc<Mutex<HashMap<String, u32>>>,
    /// The permissions of this one cannot be changed.
    pub not_mine: &'static str,
    /// This path becomes a link to the other one as soon as its folder was listed.
    pub swap: Option<(&'static str, &'static str)>,
    pub swapped: Arc<AtomicBool>,
    /// Whether permissions can be set without following links. "Some(false)" is a server that
    /// says so, but always fails.
    pub lsetstat: Option<bool>,
    /// The server only tidies a path when it is asked for the real one.
    pub plain_realpath: bool,
}

enum Open {
    File(fs::File),
    Memory(&'static [u8]),
    Folder(Option<Vec<File>>),
    Endless(Vec<File>),
}

pub struct FileServer {
    setup: Setup,
    open: HashMap<u32, Open>,
    last: u32,
}

type Reply<T> = Result<T, StatusReply>;

fn failed(e: std::io::Error) -> StatusReply {
    match e.kind() {
        std::io::ErrorKind::NotFound => StatusCode::NoSuchFile.into(),
        std::io::ErrorKind::PermissionDenied => StatusCode::PermissionDenied.into(),
        _ => StatusCode::Failure.with_message(e.to_string()),
    }
}

fn ok(id: u32) -> Status {
    Status { id, status_code: StatusCode::Ok, error_message: "Ok".into(), language_tag: "en-US".into() }
}

fn number(handle: &SftpHandle) -> u32 {
    handle.as_bytes().try_into().map(u32::from_be_bytes).unwrap_or(0)
}

/// Without empty parts, "." and "..".
fn tidy(path: &str) -> String {
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    format!("/{}", parts.join("/"))
}

/// What a shell would print for the script that asks when files were made.
pub fn times(root: &std::path::Path, script: &str) -> Option<String> {
    let folder = script.strip_prefix("cd '")?.split_once("' || exit 3\n")?.0.replace(r"'\''", "'");
    let since = |time: std::io::Result<std::time::SystemTime>| {
        time.ok()?.duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_secs())
    };
    let mut text = String::from("Welcome!\n1 1 .\n");
    for entry in fs::read_dir(root.join(folder.trim_start_matches('/'))).ok()?.flatten() {
        let m = entry.metadata().ok()?;
        let (made, changed) = (since(m.created())?, since(m.modified())?);
        text += &format!("{made} {changed} ./{}\n", entry.file_name().to_string_lossy());
    }
    Some(text)
}

impl FileServer {
    pub fn new(setup: Setup) -> Self {
        Self { setup, open: HashMap::new(), last: 0 }
    }

    fn links(&self) -> impl Iterator<Item = &(&'static str, &'static str)> {
        self.setup.links.iter().chain(self.setup.swap.iter().filter(|_| self.setup.swapped.load(Ordering::SeqCst)))
    }

    /// The path with links followed. The last part only when asked.
    fn real(&self, path: &SftpString, follow: bool) -> String {
        let mut path = tidy(&path.to_string_lossy());
        for _ in 0..8 {
            for (link, target) in self.links() {
                if (follow && path == *link) || path.starts_with(&format!("{link}/")) {
                    path = format!("{target}{}", &path[link.len()..]);
                }
            }
        }
        path
    }

    fn local(&self, path: &str) -> PathBuf {
        self.setup.root.join(path.trim_start_matches('/'))
    }

    fn check_new(&self, path: &str) -> Reply<()> {
        let folder = path.rsplit_once('/').map_or("", |p| p.0);
        if !self.setup.fixed.is_empty() && folder == self.setup.fixed { Err(StatusCode::PermissionDenied.into()) } else { Ok(()) }
    }

    fn attrs(&self, path: &str) -> Reply<FileAttributes> {
        if self.links().any(|l| l.0 == path) {
            let mut attrs = FileAttributes { size: Some(1), permissions: Some(0o777), mtime: Some(1), atime: Some(1), ..Default::default() };
            attrs.set_symlink(true);
            return Ok(attrs);
        }
        if path == "/odd" || path.starts_with("/odd/") {
            let mut attrs = FileAttributes { size: Some(3), permissions: Some(0o644), ..Default::default() };
            if path == "/odd" { attrs.set_dir(true) } else { attrs.set_regular(true) }
            return Ok(attrs);
        }
        let mut attrs = FileAttributes::from(&fs::symlink_metadata(self.local(path)).map_err(failed)?);
        if let Some(mode) = self.setup.modes.lock().unwrap().get(path) {
            attrs.permissions = Some(attrs.permissions.unwrap_or(0) & 0o170000 | mode);
        }
        Ok(attrs)
    }

    fn keep(&mut self, id: u32, open: Open) -> Handle {
        self.last += 1;
        self.open.insert(self.last, open);
        Handle { id, handle: SftpHandle::from(self.last.to_be_bytes().to_vec()) }
    }

    fn set(&self, path: &str, attrs: &FileAttributes) -> Reply<()> {
        if let Some(mode) = attrs.permissions {
            if path == self.setup.not_mine {
                return Err(StatusCode::PermissionDenied.into());
            }
            self.setup.modes.lock().unwrap().insert(path.into(), mode & 0o7777);
        }
        if let Some(time) = attrs.mtime {
            let file = fs::OpenOptions::new().write(true).open(self.local(path)).map_err(failed)?;
            file.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(time.into())).map_err(failed)?;
        }
        Ok(())
    }
}

impl Handler for FileServer {
    type Error = StatusReply;

    fn unimplemented(&self) -> StatusReply {
        StatusCode::OpUnsupported.into()
    }

    async fn init(&mut self, _: u32, _: HashMap<String, String>) -> Reply<Version> {
        let mut version = Version::new();
        if self.setup.posix_rename {
            version.extensions.insert("posix-rename@openssh.com".into(), "1".into());
        }
        if self.setup.lsetstat.is_some() {
            version.extensions.insert("lsetstat@openssh.com".into(), "1".into());
        }
        Ok(version)
    }

    async fn open(&mut self, id: u32, filename: SftpString, flags: OpenFlags, _: FileAttributes) -> Reply<Handle> {
        let path = self.real(&filename, true);
        if path.starts_with("/odd/") {
            return Ok(self.keep(id, Open::Memory(b"odd")));
        }
        let local = self.local(&path);
        if flags.contains(OpenFlags::CREATE) && !local.exists() {
            self.check_new(&path)?;
        }
        let file = fs::OpenOptions::from(flags).open(local).map_err(failed)?;
        Ok(self.keep(id, Open::File(file)))
    }

    async fn close(&mut self, id: u32, handle: SftpHandle) -> Reply<Status> {
        self.open.remove(&number(&handle));
        Ok(ok(id))
    }

    async fn read(&mut self, id: u32, handle: SftpHandle, offset: u64, len: u32) -> Reply<Data> {
        // Even no time at all would last until the next tick of Windows' clock.
        if !self.setup.slow.is_zero() {
            tokio::time::sleep(self.setup.slow).await;
        }
        let mut data = Vec::new();
        match self.open.get_mut(&number(&handle)) {
            Some(Open::File(file)) => {
                file.seek(SeekFrom::Start(offset)).map_err(failed)?;
                file.take(len.min(32 * 1024).into()).read_to_end(&mut data).map_err(failed)?;
            }
            Some(Open::Memory(all)) => data = all.iter().skip(offset as usize).copied().collect(),
            _ => return Err(StatusCode::Failure.into()),
        }
        if data.is_empty() { Err(StatusCode::Eof.into()) } else { Ok(Data { id, data }) }
    }

    async fn write(&mut self, id: u32, handle: SftpHandle, offset: u64, data: Vec<u8>) -> Reply<Status> {
        // Even no time at all would last until the next tick of Windows' clock.
        if !self.setup.slow.is_zero() {
            tokio::time::sleep(self.setup.slow).await;
        }
        let Some(Open::File(file)) = self.open.get_mut(&number(&handle)) else { return Err(StatusCode::Failure.into()) };
        file.seek(SeekFrom::Start(offset)).map_err(failed)?;
        file.write_all(&data).map_err(failed)?;
        Ok(ok(id))
    }

    async fn lstat(&mut self, id: u32, path: SftpString) -> Reply<Attrs> {
        Ok(Attrs { id, attrs: self.attrs(&self.real(&path, false))? })
    }

    async fn stat(&mut self, id: u32, path: SftpString) -> Reply<Attrs> {
        Ok(Attrs { id, attrs: self.attrs(&self.real(&path, true))? })
    }

    async fn fstat(&mut self, id: u32, handle: SftpHandle) -> Reply<Attrs> {
        match self.open.get(&number(&handle)) {
            Some(Open::File(file)) => Ok(Attrs { id, attrs: FileAttributes::from(&file.metadata().map_err(failed)?) }),
            _ => Err(StatusCode::Failure.into()),
        }
    }

    async fn setstat(&mut self, id: u32, path: SftpString, attrs: FileAttributes) -> Reply<Status> {
        self.set(&self.real(&path, true), &attrs)?;
        Ok(ok(id))
    }

    async fn fsetstat(&mut self, id: u32, _: SftpHandle, _: FileAttributes) -> Reply<Status> {
        Ok(ok(id))
    }

    async fn opendir(&mut self, id: u32, path: SftpString) -> Reply<Handle> {
        let path = self.real(&path, true);
        if path == "/odd" {
            let names = self.setup.odd.iter().map(|n| Ok(File { filename: SftpString::from(*n), longname: String::new(), attrs: self.attrs("/odd/x")? }));
            let names = names.collect::<Reply<_>>()?;
            let open = if self.setup.endless { Open::Endless(names) } else { Open::Folder(Some(names)) };
            return Ok(self.keep(id, open));
        }
        if self.setup.modes.lock().unwrap().get(&path).is_some_and(|mode| mode & 0o500 != 0o500) {
            return Err(StatusCode::PermissionDenied.into());
        }
        let mut names = Vec::new();
        for entry in fs::read_dir(self.local(&path)).map_err(failed)? {
            let name = entry.map_err(failed)?.file_name().to_string_lossy().into_owned();
            let attrs = self.attrs(&format!("{}/{name}", path.trim_end_matches('/')))?;
            let longname = format!("-rw-r--r--    1 web      staff    {:8} Jan  1 00:00 {name}", attrs.size.unwrap_or(0));
            names.push(File { filename: name.into(), longname, attrs });
        }
        for (link, _) in &self.setup.links {
            let (folder, name) = link.rsplit_once('/').unwrap_or_default();
            if tidy(folder) == path {
                names.push(File { filename: SftpString::from(name), longname: String::new(), attrs: self.attrs(link)? });
            }
        }
        if self.setup.swap.is_some_and(|s| s.0.rsplit_once('/').is_some_and(|s| s.0 == path)) {
            self.setup.swapped.store(true, Ordering::SeqCst);
        }
        Ok(self.keep(id, Open::Folder(Some(names))))
    }

    async fn readdir(&mut self, id: u32, handle: SftpHandle) -> Reply<Name> {
        match self.open.get_mut(&number(&handle)) {
            Some(Open::Endless(files)) => Ok(Name { id, files: files.clone() }),
            Some(Open::Folder(names)) => names.take().filter(|n| !n.is_empty()).map(|files| Name { id, files }).ok_or(StatusCode::Eof.into()),
            _ => Err(StatusCode::Failure.into()),
        }
    }

    async fn remove(&mut self, id: u32, path: SftpString) -> Reply<Status> {
        let path = self.real(&path, false);
        if let Some(i) = self.setup.links.iter().position(|l| l.0 == path) {
            self.setup.links.remove(i);
            return Ok(ok(id));
        }
        tokio::time::sleep(self.setup.slow_delete).await;
        fs::remove_file(self.local(&path)).map_err(failed)?;
        Ok(ok(id))
    }

    async fn mkdir(&mut self, id: u32, path: SftpString, _: FileAttributes) -> Reply<Status> {
        let path = self.real(&path, false);
        self.check_new(&path)?;
        fs::create_dir(self.local(&path)).map_err(failed)?;
        Ok(ok(id))
    }

    async fn rmdir(&mut self, id: u32, path: SftpString) -> Reply<Status> {
        fs::remove_dir(self.local(&self.real(&path, false))).map_err(failed)?;
        Ok(ok(id))
    }

    async fn readlink(&mut self, id: u32, path: SftpString) -> Reply<Name> {
        let path = self.real(&path, false);
        let link = self.setup.links.iter().find(|l| l.0 == path).ok_or(StatusCode::Failure)?;
        Ok(Name { id, files: vec![File::dummy(link.1)] })
    }

    async fn realpath(&mut self, id: u32, path: SftpString) -> Reply<Name> {
        Ok(Name { id, files: vec![File::dummy(if self.setup.plain_realpath { tidy(&path.to_string_lossy()) } else { self.real(&path, true) })] })
    }

    async fn rename(&mut self, id: u32, from: SftpString, to: SftpString) -> Reply<Status> {
        let (from, to) = (self.local(&self.real(&from, false)), self.local(&self.real(&to, false)));
        if to.exists() {
            return Err(StatusCode::Failure.into());
        }
        fs::rename(from, to).map_err(failed)?;
        Ok(ok(id))
    }

    async fn extended(&mut self, id: u32, request: String, data: Vec<u8>) -> Reply<Packet> {
        let text = |at: usize| -> Option<(SftpString, usize)> {
            let len = u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?) as usize;
            Some((SftpString::from(data.get(at + 4..at + 4 + len)?), at + 4 + len))
        };
        if request == "lsetstat@openssh.com" && let Some(works) = self.setup.lsetstat {
            let (path, next) = text(0).ok_or(StatusCode::BadMessage)?;
            let path = self.real(&path, false);
            // Only the permissions are there.
            let [0, 0, 0, 4, mode @ ..] = &data[next..] else { return Err(StatusCode::BadMessage.into()) };
            let mode = u32::from_be_bytes(mode.try_into().map_err(|_| StatusCode::BadMessage)?);
            if !works || self.links().any(|l| l.0 == path) {
                return Err(StatusCode::Failure.into());
            }
            self.set(&path, &FileAttributes { permissions: Some(mode), ..FileAttributes::empty() })?;
            return Ok(ok(id).into());
        }
        if request != "posix-rename@openssh.com" || !self.setup.posix_rename {
            return Err(StatusCode::OpUnsupported.into());
        }
        let (from, next) = text(0).ok_or(StatusCode::BadMessage)?;
        let (to, _) = text(next).ok_or(StatusCode::BadMessage)?;
        fs::rename(self.local(&self.real(&from, false)), self.local(&self.real(&to, false))).map_err(failed)?;
        Ok(ok(id).into())
    }
}

//! Files of a server that are open in an editor on this PC.

use std::{
    path::{Path, PathBuf},
    time::SystemTime,
};

use shellhero_core::ssh::sftp::{Pace, RemotePath, Stamp};

/// Tells one version of the copy on this PC from another.
pub type Version = (SystemTime, u64);

pub fn version(path: &Path) -> Option<Version> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.modified().ok()?, m.len()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// On its way to this PC.
    Opening,
    Open,
    Uploading(Version),
    /// Not the version on the server that was opened, or gone. Nothing was written.
    Changed(Option<Stamp>),
    Failed(String),
}

pub struct Edit {
    /// The number of the request that is under way.
    pub ticket: u64,
    pub name: String,
    pub remote: RemotePath,
    pub local: PathBuf,
    /// What the server had last.
    pub server: Option<Stamp>,
    pub state: State,
    pub uploaded: bool,
    /// Bytes on their way, and all of them.
    pub done: (u64, u64),
    pub pace: Pace,
    /// The user does not want to wait for it.
    pub stopped: bool,
    /// The version on the server.
    sent: Option<Version>,
    /// The last one that was tried.
    tried: Option<Version>,
    /// The one there was when last looked.
    seen: Option<Version>,
}

impl Edit {
    pub fn new(ticket: u64, name: String, remote: RemotePath, local: PathBuf) -> Self {
        Self { ticket, name, remote, local, server: None, state: State::Opening, uploaded: false, done: (0, 0), pace: Pace::default(), stopped: false, sent: None, tried: None, seen: None }
    }

    pub fn opened(&mut self, server: Stamp, now: Option<Version>) {
        (self.server, self.state) = (Some(server), State::Open);
        (self.sent, self.tried, self.seen) = (now, now, now);
    }

    /// Whether there are changes the server does not have.
    pub fn is_unsent(&self) -> bool {
        self.seen != self.sent
    }

    /// Takes the version there is now, and returns it if it should be uploaded. Only when it did
    /// not change since the last look, because an editor may still be writing.
    pub fn look(&mut self, now: Option<Version>) -> Option<Version> {
        // Some editors delete the file for a moment.
        let now = now?;
        let settled = self.seen.replace(now) == Some(now);
        let free = matches!(self.state, State::Open | State::Failed(_));
        (settled && free && self.tried != Some(now) && self.sent != Some(now)).then_some(now)
    }

    pub fn uploading(&mut self, version: Version, ticket: u64) {
        (self.state, self.tried, self.ticket) = (State::Uploading(version), Some(version), ticket);
        (self.done, self.pace) = ((0, 0), Pace::default());
    }

    pub fn uploaded(&mut self, server: Stamp) {
        if let State::Uploading(version) = self.state {
            self.sent = Some(version);
        }
        (self.server, self.state, self.uploaded) = (Some(server), State::Open, true);
    }

    /// Uploads it again, also when nothing changed since.
    pub fn retry(&mut self) {
        (self.state, self.tried) = (State::Open, self.sent);
    }

    /// Without a connection nothing is under way. Changes wait for the next one.
    pub fn lost(&mut self) {
        if matches!(self.state, State::Uploading(_) | State::Failed(_)) {
            self.retry();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn changes_are_uploaded_once() {
        let at = |n| Some((SystemTime::UNIX_EPOCH + Duration::from_secs(n), 1));
        let stamp = Stamp { size: 1, modified: Some(1) };
        let mut e = Edit::new(1, "a".into(), "/a".into(), "a".into());
        assert_eq!(e.look(at(1)), None);
        e.opened(stamp, at(1));
        assert_eq!((e.look(at(1)), e.is_unsent()), (None, false));
        // Still being written, then done.
        assert_eq!((e.look(at(2)), e.look(None), e.look(at(3))), (None, None, None));
        assert_eq!((e.look(at(3)), e.is_unsent()), (at(3), true));
        e.uploading(at(3).unwrap(), 2);
        // Saved again meanwhile.
        assert_eq!((e.look(at(4)), e.look(at(4))), (None, None));
        e.uploaded(stamp);
        assert!(e.is_unsent());
        assert_eq!(e.look(at(4)), at(4));
        e.uploading(at(4).unwrap(), 3);
        e.state = State::Failed("no".into());
        assert_eq!(e.look(at(4)), None);
        e.retry();
        assert_eq!(e.look(at(4)), at(4));
        e.uploading(at(4).unwrap(), 4);
        e.lost();
        assert_eq!(e.look(at(4)), at(4));
        e.uploading(at(4).unwrap(), 5);
        e.uploaded(stamp);
        assert_eq!((e.look(at(4)), e.is_unsent()), (None, false));
        // A question waits for its answer, whatever is saved.
        e.state = State::Changed(None);
        assert_eq!((e.look(at(5)), e.look(at(5))), (None, None));
    }
}

//! The order and the columns of a list of files, and the folders that were open before.

use std::{
    cmp::Ordering,
    collections::HashMap,
    time::Duration,
};

use shellhero_core::{
    ssh::sftp::{self, Entry, Kind, Listing, RemotePath},
    store::{FileColumn, FileList},
};

/// All but the name, which is always there.
pub const COLUMNS: [FileColumn; 6] = [
    FileColumn::Extension,
    FileColumn::Size,
    FileColumn::Permissions,
    FileColumn::Owner,
    FileColumn::Modified,
    FileColumn::Created,
];

pub const GAP: f32 = 12.;
pub const NARROWEST: f32 = 50.;
const NAME: f32 = 160.;

pub fn label(column: FileColumn) -> &'static str {
    match column {
        FileColumn::Name => "Name",
        FileColumn::Extension => "Extension",
        FileColumn::Size => "Size",
        FileColumn::Permissions => "Permissions",
        FileColumn::Owner => "Owner",
        FileColumn::Modified => "Modified",
        FileColumn::Created => "Created",
    }
}

pub fn width(column: FileColumn, list: &FileList) -> f32 {
    let usual = match column {
        FileColumn::Name | FileColumn::Extension | FileColumn::Size => 90.,
        FileColumn::Permissions => 110.,
        FileColumn::Owner => 130.,
        // Room for the scrollbar too.
        FileColumn::Modified | FileColumn::Created => 150.,
    };
    list.widths.get(&column).map_or(usual, |w| w.clamp(NARROWEST, 2000.))
}

/// The columns to draw with their widths, and how much room the name has to spare.
/// Some are left out where the name would have too little.
pub fn fit(list: &FileList, room: f32) -> (Vec<(FileColumn, f32)>, f32) {
    let mut shown: Vec<_> = COLUMNS.into_iter().filter(|c| list.shows(*c)).map(|c| (c, width(c, list))).collect();
    let spare = |shown: &[(FileColumn, f32)]| room - NAME - shown.iter().map(|(_, w)| w + GAP).sum::<f32>();
    use FileColumn::*;
    for least in [Owner, Permissions, Created, Extension, Modified, Size] {
        if spare(&shown) >= 0. {
            break;
        }
        shown.retain(|(c, _)| *c != least);
    }
    let left = spare(&shown).max(0.);
    (shown, left)
}

/// Without the dot. Files such as ".profile" and folders have none.
pub fn extension(entry: &Entry) -> &str {
    match entry.name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() && entry.kind != Kind::Folder => extension,
        _ => "",
    }
}

fn compare(a: &str, b: &str) -> Ordering {
    a.chars().flat_map(char::to_lowercase).cmp(b.chars().flat_map(char::to_lowercase))
}

/// Folders always come first. What is equal goes by name.
pub fn sort(entries: &mut [Entry], by: FileColumn, descending: bool) {
    entries.sort_by_cached_key(|e| (e.name.to_lowercase(), e.path.clone()));
    if by == FileColumn::Name && descending {
        entries.reverse();
    }
    entries.sort_by(|a, b| {
        let order = match by {
            FileColumn::Name => Ordering::Equal,
            FileColumn::Extension => compare(extension(a), extension(b)),
            FileColumn::Size => a.size.cmp(&b.size),
            FileColumn::Permissions => a.permissions.cmp(&b.permissions),
            FileColumn::Owner => compare(&a.owner, &b.owner),
            FileColumn::Modified => a.modified.cmp(&b.modified),
            FileColumn::Created => a.created.cmp(&b.created),
        };
        // The size of a folder is not shown.
        let order = if by == FileColumn::Size && a.kind == Kind::Folder { Ordering::Equal } else { order };
        (a.kind != Kind::Folder).cmp(&(b.kind != Kind::Folder)).then(if descending { order.reverse() } else { order })
    });
}

/// Every folder on the way to a path, with its name.
pub fn steps(path: &RemotePath) -> Vec<(String, RemotePath)> {
    let bytes = path.as_bytes();
    let mut steps = vec![("/".to_owned(), RemotePath::from("/"))];
    let mut start = 0;
    for end in (0..=bytes.len()).filter(|i| bytes.get(*i).is_none_or(|b| *b == b'/')) {
        if end > start {
            steps.push((sftp::shown(&bytes[start..end]), RemotePath::from(&bytes[..end])));
        }
        start = end + 1;
    }
    steps
}

/// Such as "3m 20s left".
pub fn left(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds}s left"),
        60..3600 => format!("{}m {}s left", seconds / 60, seconds % 60),
        3600..86400 => format!("{}h {}m left", seconds / 3600, seconds / 60 % 60),
        _ => format!("{}d {}h left", seconds / 86400, seconds / 3600 % 24),
    }
}

/// Such as "2h".
pub fn age(age: Duration) -> String {
    let seconds = age.as_secs();
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m", seconds / 60),
        3600..86400 => format!("{}h", seconds / 3600),
        _ => format!("{}d", seconds / 86400),
    }
}

/// Folders that were open before, to show at once while they are read again.
#[derive(Default)]
pub struct Cache {
    /// The one left last is at the end.
    folders: Vec<Listing>,
    /// Where paths really lead, such as those of links.
    real: HashMap<RemotePath, RemotePath>,
}

/// Files in all of them together.
const MOST: usize = 200_000;

impl Cache {
    pub fn put(&mut self, listing: Listing) {
        self.folders.retain(|l| l.path != listing.path);
        self.folders.push(listing);
        // An empty folder takes room too.
        let mut room = MOST;
        let fits = self.folders.iter().rev().take_while(|l| {
            let size = l.entries.len() + 10;
            let fits = size <= room;
            room = room.saturating_sub(size);
            fits
        });
        let gone = self.folders.len() - fits.count();
        self.folders.drain(..gone);
    }

    pub fn take(&mut self, path: &RemotePath) -> Option<Listing> {
        let path = self.real.get(path).unwrap_or(path);
        let i = self.folders.iter().position(|l| l.path == *path)?;
        Some(self.folders.remove(i))
    }

    pub fn leads(&mut self, from: RemotePath, to: &RemotePath) {
        if self.real.len() >= 1000 {
            self.real.clear();
        }
        if from == *to {
            self.real.remove(&from);
        } else {
            self.real.insert(from, to.clone());
        }
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    fn entry(name: &str, kind: Kind, size: u64) -> Entry {
        Entry {
            path: name.into(),
            name: name.into(),
            kind,
            link: false,
            broken: false,
            size,
            modified: None,
            created: None,
            mode: None,
            permissions: String::new(),
            owner: String::new(),
        }
    }

    fn sorted(by: FileColumn, descending: bool) -> String {
        let mut all = [
            entry("b.txt", Kind::File, 3),
            entry("A.zip", Kind::File, 1),
            entry("z.d", Kind::Folder, 9),
            entry("C", Kind::Folder, 4),
            entry(".rc", Kind::File, 2),
            entry("c.TXT", Kind::File, 3),
        ];
        sort(&mut all, by, descending);
        all.map(|e| e.name).join(" ")
    }

    #[test]
    fn folders_come_first_in_every_order() {
        assert_eq!(sorted(FileColumn::Name, false), "C z.d .rc A.zip b.txt c.TXT");
        assert_eq!(sorted(FileColumn::Name, true), "z.d C c.TXT b.txt A.zip .rc");
        assert_eq!(sorted(FileColumn::Extension, false), "C z.d .rc b.txt c.TXT A.zip");
        assert_eq!(sorted(FileColumn::Size, true), "C z.d b.txt c.TXT .rc A.zip");
    }

    #[test]
    fn ages_are_short() {
        let age = |seconds| age(Duration::from_secs(seconds));
        assert_eq!([age(0), age(59), age(60), age(3599)], ["0s", "59s", "1m", "59m"]);
        assert_eq!([age(3600), age(2 * 3600 + 1800), age(86400), age(100 * 86400)], ["1h", "2h", "1d", "100d"]);
    }

    #[test]
    fn a_path_has_steps() {
        let steps = |path: &str| steps(&path.into()).into_iter().map(|(n, p)| format!("{n}={}", sftp::shown(p.as_bytes()))).collect::<Vec<_>>();
        assert_eq!(steps("/a/b b/c"), ["/=/", "a=/a", "b b=/a/b b", "c=/a/b b/c"]);
        assert_eq!(steps("/"), ["/=/"]);
    }

    #[test]
    fn a_narrow_window_leaves_columns_out() {
        let list = FileList::default();
        let names = |room| fit(&list, room).0.into_iter().map(|(c, _)| label(c)).collect::<Vec<_>>();
        assert_eq!(names(1000.), ["Size", "Permissions", "Owner", "Modified"]);
        // Hiding it also ends sorting by it, which would need the same slow answer.
        let mut with = FileList { sort: FileColumn::Created, ..list.clone() };
        with.show(FileColumn::Created, true);
        assert!(fit(&with, 1000.).0.iter().any(|(c, _)| *c == FileColumn::Created));
        with.show(FileColumn::Created, false);
        assert_eq!(with, list);
        assert_eq!(names(450.), ["Size", "Modified"]);
        assert_eq!(names(100.), [""; 0]);
        let list = FileList { hidden: vec![FileColumn::Size], widths: [(FileColumn::Owner, 1.)].into(), ..list };
        assert_eq!(fit(&list, 1000.).0[2], (FileColumn::Owner, NARROWEST));
    }

    #[test]
    fn the_cache_forgets_the_oldest() {
        let folder = |path: &str, files| Listing {
            path: path.into(),
            entries: vec![entry("x", Kind::File, 0); files],
            read: Instant::now(),
        };
        let mut cache = Cache::default();
        cache.put(folder("/a", MOST / 2));
        cache.put(folder("/b", MOST / 3));
        cache.put(folder("/c", MOST / 3));
        assert!(cache.take(&"/a".into()).is_none());
        cache.leads("/link".into(), &"/b".into());
        assert_eq!(cache.take(&"/link".into()).unwrap().path, "/b");
        assert!(cache.take(&"/b".into()).is_none());
        cache.put(folder("/huge", MOST));
        assert!(cache.take(&"/huge".into()).is_none());
    }
}

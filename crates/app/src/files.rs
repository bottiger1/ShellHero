//! What a tab shows for the files of a server.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use gpui_kit::{
    AnyElement, AnyWindowHandle, App, Context, Div, Entity, ExternalPaths, FocusHandle, Focusable as _, KeyDownEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathPromptOptions, Pixels, Point, Render, ScrollHandle,
    SharedString, Subscription, Task,
    UniformListScrollHandle, Window,
    assets::IconName as Lucide,
    component::{
        ActiveTheme as _, Disableable as _, Icon, IconName, Selectable as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputEvent, InputState},
        menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
        notification::Notification,
        progress::Progress,
        scroll::ScrollableElement as _,
        tooltip::Tooltip,
    },
    canvas, div, point, prelude::*, px, uniform_list,
};
use shellhero_core::{
    ssh::sftp::{self, Ask, Job, Kind, Listing, Pace, RemotePath, Saved, Source, State, Task as Work, Told},
    store::{FileColumn, FileList, new_id},
};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use crate::{
    dialogs::{self, column, hint, line, problem},
    drag_out,
    editing::{self, Edit, version},
    file_list::{COLUMNS, Cache, GAP, NARROWEST, age, extension, fit, label, left, sort, steps},
    icons::{Art, ArtButton as _, file_picture},
    platform::local_time,
    shared::{self, Shared},
};

const ROW: f32 = 28.;
/// From when on the age of the folder shown is told.
const OLD: Duration = Duration::from_secs(60);

/// Such as "1.2 MB".
pub fn size(bytes: u64) -> String {
    let mut value = bytes as f64;
    let mut unit = 0;
    // Before it would be shown as 1024.0.
    while value >= 1023.95 && unit < 4 {
        value /= 1024.;
        unit += 1;
    }
    let name = ["bytes", "KB", "MB", "GB", "TB"][unit];
    if unit == 0 { format!("{bytes} {name}") } else { format!("{value:.1} {name}") }
}

/// Such as "500 KB/s". Zero is no limit.
fn speed(limit: u64) -> String {
    match limit {
        0 => "No limit".into(),
        _ if limit.is_multiple_of(1 << 20) => format!("{} MB/s", limit >> 20),
        _ => format!("{} KB/s", limit >> 10),
    }
}

/// Speed limits to choose from.
const LIMITS: [u64; 7] = [0, 100 << 10, 500 << 10, 1 << 20, 2 << 20, 5 << 20, 10 << 20];

fn items(n: usize, one: &str) -> String {
    if n == 1 { one.to_owned() } else { format!("{n} items") }
}

/// The left button went down on a file.
struct Pressed {
    at: Point<Pixels>,
    /// Selects only this one if nothing is dragged.
    alone: Option<RemotePath>,
}

/// Selecting what a frame drawn with the mouse touches.
struct Band {
    /// In the list, which can scroll meanwhile.
    from: Point<Pixels>,
    /// In the window.
    mouse: Point<Pixels>,
    drawn: bool,
    /// What was selected before.
    keep: HashSet<RemotePath>,
    _scroll: Task<()>,
}

/// The edge of a column is being dragged.
struct Resizing {
    column: FileColumn,
    from: Pixels,
    width: f32,
    widest: f32,
    now: f32,
}

pub struct FilesView {
    /// The saved server, which keeps the bookmarks.
    server: String,
    /// Nothing while there is no connection.
    asks: Option<UnboundedSender<Ask>>,
    /// For dragging files out.
    source: Option<Source>,
    /// Why there are no files to see.
    problem: Option<String>,
    listing: Option<Listing>,
    /// The number of the listing being waited for.
    waiting: Option<(u64, RemotePath)>,
    /// The folder shown is the one being waited for.
    again: bool,
    /// Whether the server was asked when the files in the folder shown were made.
    asked_created: bool,
    /// Folders that were open before. The one shown is not in it.
    cache: Cache,
    /// Where to start, in a tab that is opened again.
    pub first: Option<String>,
    /// The folder shown is yet to be saved.
    unsaved: bool,
    /// Where it was before a folder from the cache was shown that is still being read.
    back: Option<RemotePath>,
    /// The order the listing is in.
    order: (FileColumn, bool),
    /// The columns that are drawn, and the room left for the name.
    columns: (Vec<(FileColumn, f32)>, f32),
    resizing: Option<Resizing>,
    tickets: u64,
    selected: HashSet<RemotePath>,
    jobs: Vec<Job>,
    edits: Vec<Edit>,
    /// Where files are while they are edited. Made when needed.
    folder: Option<PathBuf>,
    /// Where a selection with Shift starts.
    anchor: Option<RemotePath>,
    /// The mouse button went down on a name, not beside it.
    on_name: bool,
    pressed: Option<Pressed>,
    band: Option<Band>,
    /// Drags that may still be copying.
    dragged: Vec<Arc<AtomicBool>>,
    path: Entity<InputState>,
    /// The path is a text field, not steps to click.
    typing: bool,
    steps: ScrollHandle,
    /// Of the window, when it was last drawn.
    width: Pixels,
    scroll: UniformListScrollHandle,
    /// Shared with the tab.
    focus: FocusHandle,
    window: AnyWindowHandle,
    _typed: Subscription,
    _settings: Subscription,
    _receive: Task<()>,
    _watch: Task<()>,
    _remember: Task<()>,
    _older: Task<()>,
}

impl FilesView {
    pub fn new(server: String, focus: FocusHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (path, typed) = Self::path_field("", window, cx);
        Self {
            server,
            asks: None,
            source: None,
            problem: None,
            listing: None,
            waiting: None,
            again: false,
            asked_created: false,
            cache: Cache::default(),
            first: None,
            unsaved: false,
            back: None,
            order: Default::default(),
            columns: Default::default(),
            resizing: None,
            tickets: 0,
            selected: HashSet::new(),
            jobs: Vec::new(),
            edits: Vec::new(),
            folder: None,
            anchor: None,
            on_name: false,
            pressed: None,
            band: None,
            dragged: Vec::new(),
            path,
            typing: false,
            steps: ScrollHandle::new(),
            width: px(0.),
            scroll: UniformListScrollHandle::new(),
            focus,
            window: window.window_handle(),
            _typed: typed,
            // Bookmarks, the order and the columns, which another tab can change.
            _settings: cx.observe_global::<Shared>(|this, cx| {
                this.ask_created(cx);
                cx.notify();
            }),
            _receive: Task::ready(()),
            _watch: Task::ready(()),
            _remember: Task::ready(()),
            // The age of the folder shown, in the status line.
            _older: cx.spawn(async move |this, cx| {
                let mut said = None;
                loop {
                    cx.background_executor().timer(Duration::from_secs(5)).await;
                    let told = this.update(cx, |this, cx| {
                        let now = this.progress();
                        if now != said {
                            said = now;
                            cx.notify();
                        }
                    });
                    if told.is_err() {
                        return;
                    }
                }
            }),
        }
    }

    fn path_field(text: &str, window: &mut Window, cx: &mut Context<Self>) -> (Entity<InputState>, Subscription) {
        let path = dialogs::text(text, "Folder", window, cx);
        let typed = cx.subscribe_in(&path, window, |this, path, e: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = e {
                let typed = path.read(cx).value();
                // What is shown may stand for a name that is not text.
                let to = match &this.listing {
                    Some(l) if sftp::shown(l.path.as_bytes()) == typed.as_str() => l.path.clone(),
                    _ => RemotePath::from(typed.trim()),
                };
                this.typing = false;
                this.go(to, cx);
                this.focus.focus(window, cx);
            }
        });
        (path, typed)
    }

    /// Goes on in another window.
    pub fn move_to(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.window = window.window_handle();
        // Text fields belong to the window they were made in.
        let text = self.path.read(cx).value();
        (self.path, self._typed) = Self::path_field(&text, window, cx);
        self.pressed = None;
        self.band = None;
        self.resizing = None;
        cx.notify();
    }

    /// What closing would end, if anything.
    pub fn warning(&self) -> Option<String> {
        let does = |what: fn(Work) -> bool| self.asks.is_some() && self.jobs.iter().any(|j| !j.state.ended() && what(j.task));
        let deleting = does(|task| task == Work::Delete);
        let changing = does(|task| task == Work::Permissions);
        let copying = does(Work::copies)
            || self.asks.is_some() && (self.dragged.iter().any(|d| d.load(Ordering::Relaxed))
                || self.edits.iter().any(|e| matches!(e.state, editing::State::Uploading(_))));
        let names = |unsent: bool| {
            let names: Vec<_> = self.edits.iter().filter(|e| e.is_unsent() == unsent).map(|e| e.name.as_str()).collect();
            names.first().map(|first| items(names.len(), first))
        };
        if copying || deleting || changing {
            let what = [(copying, "copied"), (deleting, "deleted"), (changing, "changed")];
            let what: Vec<_> = what.into_iter().filter(|w| w.0).map(|w| w.1).collect();
            Some(format!("Files are still being {}. Closing stops that.", what.join(" and ")))
        } else if let Some(names) = names(true) {
            Some(format!("Changes to {names} were not uploaded."))
        } else {
            names(false).map(|names| format!("After closing, changes to {names} in the editor are no longer uploaded."))
        }
    }

    /// Starts when there is a connection, also a new one.
    pub fn start(&mut self, files: sftp::Files, cx: &mut Context<Self>) {
        self.asks = Some(files.asks);
        self.problem = None;
        let mut told = files.told;
        self._receive = cx.spawn(async move |this, cx| {
            while let Some(message) = told.recv().await {
                let Ok(window) = this.read_with(cx, |this, _| this.window) else { return };
                let _ = window.update(cx, |_, window, cx| this.update(cx, |this, cx| this.receive(message, window, cx)));
            }
        });
        let last = || Shared::get(cx).store.server(&self.server).and_then(|s| s.last_folder.clone());
        let path = match &self.listing {
            Some(listing) => listing.path.clone(),
            None => RemotePath::from(self.first.take().or_else(last).unwrap_or_default().as_str()),
        };
        self.go(path, cx);
    }

    pub fn lost(&mut self, cx: &mut Context<Self>) {
        self.asks = None;
        self.source = None;
        self.waiting = None;
        self.back = None;
        self.cache.clear();
        self.problem = None;
        self._receive = Task::ready(());
        for job in self.jobs.iter_mut().filter(|j| !j.state.ended()) {
            job.state = State::Failed("The connection was lost.".into());
        }
        self.edits.iter().filter(|e| e.state == editing::State::Opening).for_each(forget);
        self.edits.retain(|e| e.state != editing::State::Opening);
        self.edits.iter_mut().for_each(Edit::lost);
        cx.notify();
    }

    /// The tab is closed. Leaves nothing on this PC, except changes that are nowhere else.
    pub fn end(&mut self, cx: &mut Context<Self>) {
        self.save_folder(cx);
        self._watch = Task::ready(());
        for mut edit in self.edits.drain(..) {
            edit.look(version(&edit.local));
            forget(&edit);
        }
        if let Some(folder) = self.folder.take() {
            // Only when it is empty.
            let _ = std::fs::remove_dir(folder);
        }
    }

    fn receive(&mut self, message: Told, window: &mut Window, cx: &mut Context<Self>) {
        match message {
            Told::Listed { ticket, result } => {
                let Some((_, asked)) = self.waiting.take_if(|(t, _)| *t == ticket) else { return };
                let back = self.back.take();
                match result {
                    Ok(mut listing) => {
                        self.cache.leads(asked.clone(), &listing.path);
                        // This one is newer.
                        if let Some(old) = self.cache.take(&listing.path) {
                            listing.keep_times(&old);
                        }
                        self.show(listing);
                        self.asked_created = false;
                        self.ask_created(cx);
                        self.remember(cx);
                    }
                    // The folder of the last time may be gone, and the user's own does not have to exist.
                    Err(_) if self.listing.is_none() && asked.as_bytes() != b"/" => {
                        self.go(RemotePath::from(if asked.is_empty() { "/" } else { "" }), cx);
                    }
                    Err(e) => {
                        if let Some(back) = back {
                            self.listing = None;
                            self.go(back, cx);
                        }
                        if self.listing.is_none() && self.waiting.is_none() {
                            self.problem = Some(e);
                        } else {
                            window.push_notification(Notification::error(e), cx);
                        }
                    }
                }
            }
            Told::Created { path, times } => {
                if let Some(listing) = self.listing.as_mut().filter(|l| l.path == path) {
                    listing.add_times(times);
                    if self.order.0 == FileColumn::Created {
                        sort(&mut listing.entries, self.order.0, self.order.1);
                    }
                }
            }
            Told::Editing { ticket, done, total, pace } => {
                self.edits.iter_mut().filter(|e| e.ticket == ticket).for_each(|e| (e.done, e.pace) = ((done, total), pace));
            }
            Told::Changed(result) => {
                if let Err(e) = result {
                    window.push_notification(Notification::error(e), cx);
                }
                self.reload(cx);
            }
            Told::Jobs(jobs) => self.jobs = jobs,
            Told::Ready(source) => self.source = Some(source),
            Told::Fetched { ticket, result } => self.fetched(ticket, result, window, cx),
            Told::Saved { ticket, result } => self.saved(ticket, result, cx),
            Told::Refused(why) => self.problem = Some(why),
        }
        cx.notify();
    }

    pub fn ask(&self, ask: Ask) {
        if let Some(asks) = &self.asks {
            let _ = asks.send(ask);
        }
    }

    /// Asks when the files were made, once for each time the folder is read and only if it shows.
    fn ask_created(&mut self, cx: &App) {
        let list = &Shared::settings(cx).file_list;
        let wanted = list.shows(FileColumn::Created);
        if let Some(listing) = &self.listing
            && wanted
            && self.waiting.is_none()
            && !std::mem::replace(&mut self.asked_created, true)
        {
            self.ask(Ask::Created(listing.path.clone()));
        }
    }

    /// Whether there is something to stay with instead of the folder being read.
    pub fn can_stay(&self) -> bool {
        self.waiting.is_some() && self.listing.is_some()
    }

    /// Stays with what is shown.
    pub fn stay(&mut self, cx: &mut Context<Self>) {
        self.ask(Ask::StopList);
        (self.waiting, self.back) = (None, None);
        cx.notify();
    }

    pub fn go(&mut self, path: RemotePath, cx: &mut Context<Self>) {
        if self.asks.is_none() {
            return;
        }
        self.problem = None;
        self.tickets += 1;
        self.waiting = Some((self.tickets, path.clone()));
        self.ask(Ask::List { path: path.clone(), ticket: self.tickets });
        self.again = self.listing.as_ref().is_some_and(|l| l.path == path);
        // Shown as it was, until the answer is here.
        if let Some(listing) = self.cache.take(&path) {
            let from = self.listing.as_ref().map(|l| l.path.clone());
            self.back = self.back.take().or(from);
            self.show(listing);
            self.again = true;
        }
        cx.notify();
    }

    /// Scrolls the path to its right end. Going too far is corrected when it is drawn.
    fn show_end(&self) {
        self.steps.set_offset(point(px(-1_000_000.), px(0.)));
    }

    fn show(&mut self, mut listing: Listing) {
        if let Some(old) = self.listing.as_ref().filter(|l| l.path == listing.path) {
            listing.keep_times(old);
        }
        sort(&mut listing.entries, self.order.0, self.order.1);
        if self.listing.as_ref().is_none_or(|l| l.path != listing.path) {
            self.scroll = UniformListScrollHandle::new();
            self.show_end();
            (self.pressed, self.band, self.anchor) = (None, None, None);
            if let Some(old) = self.listing.take() {
                self.cache.put(old);
            }
        }
        let there: HashSet<_> = listing.entries.iter().map(|e| &e.path).collect();
        self.selected.retain(|p| there.contains(p));
        self.listing = Some(listing);
    }

    /// Saves the folder in a moment, to not write for every click on the way.
    fn remember(&mut self, cx: &mut Context<Self>) {
        self.unsaved = true;
        self._remember = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let _ = this.update(cx, |this, cx| this.save_folder(cx));
        });
    }

    fn save_folder(&mut self, cx: &mut Context<Self>) {
        let here = self.here();
        if !std::mem::take(&mut self.unsaved) || here.is_none() {
            return;
        }
        if Shared::get(cx).store.server(&self.server).is_some_and(|s| s.last_folder != here) {
            // Not worth a message. It is only a convenience.
            let _ = Shared::change(cx, |store| {
                store.servers.iter_mut().filter(|s| s.id == self.server).for_each(|s| s.last_folder = here.clone());
            });
        }
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        // One that is on its way may have been read before the change.
        let path = match (&self.waiting, &self.listing) {
            (Some((_, path)), _) => path.clone(),
            (None, Some(listing)) => listing.path.clone(),
            (None, None) => return,
        };
        self.go(path, cx);
    }

    // --- Editing

    /// Opens a file in the chosen editor, and asks for one the first time.
    fn edit(&mut self, path: RemotePath, window: &mut Window, cx: &mut Context<Self>) {
        if Shared::settings(cx).editor.is_none() {
            let options =
                PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some("Use this editor".into()) };
            let this = cx.entity();
            return dialogs::pick_paths(options, window, cx, move |editor, window, cx| {
                let Some(editor) = editor.into_iter().next() else { return };
                match Shared::change(cx, |store| store.settings.editor = Some(editor)) {
                    Ok(()) => this.update(cx, |this, cx| this.edit(path, window, cx)),
                    Err(e) => window.push_notification(Notification::error(e), cx),
                }
            });
        }
        if let Some(edit) = self.edits.iter().find(|e| e.remote == path) {
            if edit.state != editing::State::Opening {
                launch(&edit.local, window, cx);
            }
            return;
        }
        if self.asks.is_none() {
            return;
        }
        self.tickets += 1;
        let ticket = self.tickets;
        let folder = self.folder.get_or_insert_with(|| std::env::temp_dir().join(format!("ShellHero-{}", new_id())));
        // One for each file, because names can be the same.
        let folder = folder.join(ticket.to_string());
        if let Err(e) = std::fs::create_dir_all(&folder) {
            return window.push_notification(Notification::error(format!("{}: {e}", folder.display())), cx);
        }
        let to = folder.join(sftp::local_name_of(&path));
        self.edits.push(Edit::new(ticket, sftp::name_of(&path), path.clone(), to.clone()));
        self.ask(Ask::Fetch { path, to, ticket });
        cx.notify();
    }

    fn fetched(&mut self, ticket: u64, result: Result<sftp::Stamp, String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(i) = self.edits.iter().position(|e| e.ticket == ticket) else { return };
        match result {
            Ok(stamp) => {
                let edit = &mut self.edits[i];
                edit.opened(stamp, version(&edit.local));
                launch(&edit.local, window, cx);
                self.watch(cx);
            }
            Err(e) => {
                let edit = self.edits.remove(i);
                forget(&edit);
                if !edit.stopped {
                    window.push_notification(Notification::error(format!("{}: {e}", edit.name)), cx);
                }
            }
        }
    }

    /// Looks for changes as long as anything is open.
    fn watch(&mut self, cx: &mut Context<Self>) {
        self._watch = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(500)).await;
                let Ok(files) = this.read_with(cx, |this, _| {
                    this.edits.iter().map(|e| e.local.clone()).collect::<Vec<_>>()
                }) else {
                    return;
                };
                if files.is_empty() {
                    return;
                }
                let look = async move { files.into_iter().map(|f| (version(&f), f)).collect::<Vec<_>>() };
                let found = cx.background_executor().spawn(look).await;
                if this.update(cx, |this, cx| this.look(found, cx)).is_err() {
                    return;
                }
            }
        });
    }

    fn look(&mut self, found: Vec<(Option<editing::Version>, PathBuf)>, cx: &mut Context<Self>) {
        for (now, local) in found {
            let Some(edit) = self.edits.iter_mut().find(|e| e.local == local) else { continue };
            let before = edit.is_unsent();
            let due = edit.look(now);
            if edit.is_unsent() != before {
                cx.notify();
            }
            if let (Some(version), Some(asks)) = (due, &self.asks) {
                self.tickets += 1;
                edit.uploading(version, self.tickets);
                let (from, to) = (edit.local.clone(), edit.remote.clone());
                let _ = asks.send(Ask::Save { from, to, expected: edit.server, ticket: self.tickets });
                cx.notify();
            }
        }
    }

    fn saved(&mut self, ticket: u64, result: Result<Saved, String>, cx: &mut Context<Self>) {
        let Some(edit) = self.edits.iter_mut().find(|e| e.ticket == ticket) else { return };
        match result {
            Ok(Saved::Done(stamp)) => {
                edit.uploaded(stamp);
                shared::notice(format!("Uploaded {}", edit.name), cx);
                let folder = sftp::parent(&edit.remote);
                if self.listing.as_ref().is_some_and(|l| l.path == folder) {
                    self.reload(cx);
                }
            }
            Ok(Saved::Changed(now)) => edit.state = editing::State::Changed(now),
            Err(e) => edit.state = editing::State::Failed(e),
        }
    }

    fn stop_editing(&mut self, local: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = self.edits.iter_mut().find(|e| e.local == local) else { return };
        edit.look(version(&edit.local));
        if edit.is_unsent() {
            let (this, local) = (cx.entity(), edit.local.clone());
            let title = format!("Stop editing {}?", edit.name);
            return dialogs::confirm(title, "Its last changes were not uploaded.", "Stop", window, cx, move |_, cx| {
                this.update(cx, |this, cx| {
                    this.edits.retain(|e| e.local != local);
                    cx.notify();
                });
            });
        }
        forget(edit);
        self.edits.retain(|e| e.local != local);
        cx.notify();
    }

    // --- Copying

    fn upload(&self, from: Vec<PathBuf>, to: Option<RemotePath>) {
        let to = to.or_else(|| self.listing.as_ref().map(|l| l.path.clone()));
        if let Some(to) = to.filter(|_| !from.is_empty()) {
            self.ask(Ask::Upload { from, to });
        }
    }

    fn pick_upload(&self, folders: bool, window: &mut Window, cx: &mut Context<Self>) {
        let options = PathPromptOptions { files: !folders, directories: folders, multiple: true, prompt: None };
        let Some(to) = self.listing.as_ref().map(|l| l.path.clone()) else { return };
        let this = cx.entity();
        dialogs::pick_paths(options, window, cx, move |from, _, cx| {
            // Where it was when asked, even if another folder is open by now.
            this.read(cx).ask(Ask::Upload { from, to });
        });
    }

    fn download(&self, from: Vec<RemotePath>, window: &mut Window, cx: &mut Context<Self>) {
        let options =
            PathPromptOptions { files: false, directories: true, multiple: false, prompt: Some("Download here".into()) };
        let this = cx.entity();
        dialogs::pick_paths(options, window, cx, move |to, _, cx| {
            if let Some(to) = to.into_iter().next() {
                this.read(cx).ask(Ask::Download { from, to });
            }
        });
    }

    fn delete(&self, paths: Vec<RemotePath>, window: &mut Window, cx: &mut Context<Self>) {
        let entries = self.listing.iter().flat_map(|l| &l.entries).filter(|e| paths.contains(&e.path));
        let folders = entries.filter(|e| e.kind == Kind::Folder && !e.link).count();
        let text = if folders > 0 {
            "Folders are deleted with everything in them. This cannot be undone."
        } else {
            "This cannot be undone."
        };
        let title = format!("Delete {}?", items(paths.len(), &paths.first().map(sftp::name_of).unwrap_or_default()));
        let this = cx.entity();
        dialogs::confirm(title, text, "Delete", window, cx, move |_, cx| this.read(cx).ask(Ask::Delete(paths.clone())));
    }

    /// Asks for a name in the folder that is open now.
    fn ask_name(
        &self,
        (title, ok): (&'static str, &'static str),
        initial: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
        done: impl Fn(RemotePath) -> Ask + 'static,
    ) {
        let Some(folder) = self.listing.as_ref().map(|l| l.path.clone()) else { return };
        let (this, old) = (cx.entity(), initial.to_owned());
        dialogs::ask_text(title, ok, "Name", initial, window, cx, move |name, window, cx| {
            if name.is_empty() || name == "." || name == ".." {
                return Err("Type a name.".into());
            }
            if name.contains(['/', '\0']) {
                return Err("A name cannot contain /.".into());
            }
            if name != old {
                this.read(cx).ask(done(folder.join(name.as_bytes())));
            }
            window.close_dialog(cx);
            Ok(())
        });
    }

    // --- Selecting

    /// A point of the window, in the list.
    fn in_list(&self, at: Point<Pixels>) -> Point<Pixels> {
        let scroll = &self.scroll.0.borrow().base_handle;
        at - scroll.bounds().origin - scroll.offset()
    }

    fn click(&mut self, e: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let on_name = std::mem::take(&mut self.on_name);
        let from = self.in_list(e.position);
        let Some(listing) = &self.listing else { return };
        let i = (f32::from(from.y) / ROW).floor() as usize;
        let entry = listing.entries.get(i).cloned();
        let (more, range) = (e.modifiers.control, e.modifiers.shift);
        (self.pressed, self.band) = (None, None);
        if e.click_count == 2 && !more && !range {
            if let Some(entry) = entry.filter(|e| e.kind == Kind::Folder) {
                self.go(entry.path, cx);
            }
            return;
        }
        // Files are dragged by their names, and those that are selected together. Beside the name
        // starts a frame.
        let grab = on_name && !more && !range;
        if !more && !range && !entry.as_ref().is_some_and(|e| grab && self.selected.contains(&e.path)) {
            self.selected.clear();
        }
        if let Some(entry) = entry {
            let start = self.anchor.as_ref().and_then(|a| listing.entries.iter().position(|e| e.path == *a));
            if let (true, Some(start)) = (range, start) {
                if !more {
                    self.selected.clear();
                }
                self.selected.extend(listing.entries[start.min(i)..=start.max(i)].iter().map(|e| e.path.clone()));
            } else {
                self.anchor = Some(entry.path.clone());
                if !(more && self.selected.remove(&entry.path)) {
                    self.selected.insert(entry.path.clone());
                }
                if grab {
                    self.pressed = Some(Pressed { at: e.position, alone: Some(entry.path) });
                }
            }
        }
        if self.pressed.is_none() {
            // A frame of its own starts empty.
            let keep = if more || range { self.selected.clone() } else { HashSet::new() };
            self.band = Some(Band { from, mouse: e.position, drawn: false, keep, _scroll: Task::ready(()) });
        }
        cx.notify();
    }

    fn select_all(&mut self, cx: &mut Context<Self>) {
        self.selected = self.listing.iter().flat_map(|l| &l.entries).map(|e| e.path.clone()).collect();
        cx.notify();
    }

    /// Selects what the frame touches now.
    fn draw_band(&mut self, cx: &mut Context<Self>) {
        let Some(mouse) = self.band.as_ref().map(|b| b.mouse) else { return };
        let to = self.in_list(mouse).y;
        let (Some(band), Some(listing)) = (&self.band, &self.listing) else { return };
        let row = |y: Pixels| (f32::from(y) / ROW).max(0.) as usize;
        let count = listing.entries.len();
        let (first, last) = (row(band.from.y.min(to)).min(count), (row(band.from.y.max(to)) + 1).min(count));
        self.selected = band.keep.iter().cloned().chain(listing.entries[first..last].iter().map(|e| e.path.clone())).collect();
        cx.notify();
    }

    /// Scrolls while the frame is drawn beyond the list.
    fn scroll_band(&mut self, cx: &mut Context<Self>) {
        let task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(40)).await;
                let going = this.update(cx, |this, cx| {
                    let Some(mouse) = this.band.as_ref().filter(|b| b.drawn).map(|b| b.mouse) else { return false };
                    let handle = this.scroll.0.borrow().base_handle.clone();
                    let (area, offset) = (handle.bounds(), handle.offset());
                    let step = if mouse.y < area.top() {
                        px(ROW)
                    } else if mouse.y > area.bottom() {
                        px(-ROW)
                    } else {
                        return true;
                    };
                    let y = (offset.y + step).clamp(-handle.max_offset().y, px(0.));
                    if y != offset.y {
                        handle.set_offset(point(offset.x, y));
                        this.draw_band(cx);
                    }
                    true
                });
                if !matches!(going, Ok(true)) {
                    return;
                }
            }
        });
        if let Some(band) = &mut self.band {
            band._scroll = task;
        }
    }

    fn released(&mut self, cx: &mut Context<Self>) {
        if let Some(Pressed { alone: Some(path), .. }) = self.pressed.take() {
            self.selected = HashSet::from([path]);
        }
        self.band = None;
        if let Some(Resizing { column, now, .. }) = self.resizing.take() {
            self.change_list(cx, |list| {
                list.widths.insert(column, now);
            });
        }
        cx.notify();
    }

    /// The mouse moved with something going on, anywhere.
    fn moved(&mut self, e: &MouseMoveEvent, cx: &mut Context<Self>) {
        if e.pressed_button != Some(MouseButton::Left) {
            // Let go where this window did not hear of it.
            self.pressed = None;
            return self.released(cx);
        }
        if let Some(r) = &mut self.resizing {
            // The right edge stays where it is.
            r.now = (r.width + f32::from(r.from - e.position.x)).clamp(NARROWEST, r.widest);
            return cx.notify();
        }
        if let Some(band) = &mut self.band {
            let start = !band.drawn && (e.position - band.mouse).magnitude() >= 5.;
            if band.drawn || start {
                (band.mouse, band.drawn) = (e.position, true);
                self.draw_band(cx);
            }
            if start {
                self.scroll_band(cx);
            }
            return;
        }
        let Some(pressed) = &self.pressed else { return };
        if (e.position - pressed.at).magnitude() < 5. {
            return;
        }
        self.pressed = None;
        let (Some(source), Some(listing)) = (&self.source, &self.listing) else { return };
        let from: Vec<_> = listing.entries.iter().map(|e| &e.path).filter(|p| self.selected.contains(p)).cloned().collect();
        let (tell, mut told) = unbounded_channel();
        self.dragged.retain(|d| d.load(Ordering::Relaxed));
        self.dragged.push(drag_out::start(source.clone(), from, tell));
        cx.spawn(async move |this, cx| {
            while let Some(text) = told.recv().await {
                let Ok(window) = this.read_with(cx, |this, _| this.window) else { return };
                let _ = window.update(cx, |_, window, cx| window.push_notification(Notification::error(text), cx));
            }
        })
        .detach();
    }

    // --- Bookmarks

    /// The folder shown. Nothing if its path is not text, which cannot be saved.
    pub fn here(&self) -> Option<String> {
        self.listing.as_ref().and_then(|l| String::from_utf8(l.path.as_bytes().to_vec()).ok())
    }

    /// For the status line: whether a folder is being read, and what there is to say.
    pub fn progress(&self) -> Option<(bool, String)> {
        let old = self.listing.as_ref().map(|l| l.read.elapsed());
        let cached = |least| old.filter(|old| *old >= least).map(|old| format!("Cached {}", age(old)));
        match &self.waiting {
            Some(_) if self.again => {
                let cached = cached(Duration::from_secs(1)).map(|cached| format!("{cached}, refreshing..."));
                Some((true, cached.unwrap_or_else(|| "Refreshing...".into())))
            }
            Some((_, path)) if path.is_empty() => Some((true, "Opening...".into())),
            Some((_, path)) => Some((true, format!("Opening {}...", sftp::shown(path.as_bytes())))),
            // What was just read is not worth a word.
            None => cached(OLD).map(|cached| (false, cached)),
        }
    }

    pub fn ready(&self) -> bool {
        self.asks.is_some() && self.listing.is_some()
    }

    fn render_bookmarks(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let store = &Shared::get(cx).store;
        let own = store.server(&self.server).into_iter().flat_map(|s| &s.bookmarks);
        let here = self.here();
        let marked = own.chain(&store.settings.bookmarks).any(|b| Some(b) == here.as_ref());
        let icon = if marked { Art::Bookmark.draw() } else { Art::Bookmark.draw_gray() };
        Button::new("bookmarks").small().ghost().art(icon, self.ready()).tooltip("Bookmarks").disabled(!self.ready()).on_click(cx.listener(
            |this, _, window, cx| dialogs::bookmarks::open(cx.entity(), this.server.clone(), window, cx),
        ))
    }

    // --- Order and columns

    fn change_list(&self, cx: &mut Context<Self>, f: impl FnOnce(&mut FileList)) {
        if let Err(e) = Shared::change(cx, |store| f(&mut store.settings.file_list)) {
            crate::alert(&e, cx);
        }
    }

    fn sort_by(&self, column: FileColumn, cx: &mut Context<Self>) {
        self.change_list(cx, |list| {
            // The largest and the newest are what one looks for.
            let first = matches!(column, FileColumn::Size | FileColumn::Modified | FileColumn::Created);
            list.descending = if list.sort == column { !list.descending } else { first };
            list.sort = column;
            if column == FileColumn::Created {
                list.show(column, true);
            }
        });
    }

    fn list_menu(this: &Entity<Self>, menu: PopupMenu, cx: &App) -> PopupMenu {
        let list = &Shared::settings(cx).file_list;
        let label = |column| if column == FileColumn::Created { "Created (slow)" } else { label(column) };
        let menu = [FileColumn::Name].into_iter().chain(COLUMNS).fold(menu.label("Sort by"), |menu, column| {
            let this = this.clone();
            menu.item(PopupMenuItem::new(label(column)).checked(list.sort == column).on_click(move |_, _, cx| {
                this.update(cx, |this, cx| this.sort_by(column, cx));
            }))
        });
        COLUMNS.into_iter().fold(menu.separator().label("Columns"), |menu, column| {
            let (this, shown) = (this.clone(), list.shows(column));
            menu.item(PopupMenuItem::new(label(column)).checked(shown).on_click(move |_, _, cx| {
                this.update(cx, |this, cx| {
                    this.change_list(cx, |list| list.show(column, !shown));
                });
            }))
        })
    }

    /// To make something in the folder that is open.
    fn new_menu(this: &Entity<Self>, menu: PopupMenu) -> PopupMenu {
        let (folder, file) = (this.clone(), this.clone());
        menu.item(PopupMenuItem::new("New folder...").on_click(move |_, window, cx| {
            folder.update(cx, |this, cx| this.ask_name(("New folder", "Create"), "", window, cx, Ask::MakeFolder));
        }))
        .item(PopupMenuItem::new("New file...").on_click(move |_, window, cx| {
            file.update(cx, |this, cx| this.ask_name(("New file", "Create"), "", window, cx, Ask::MakeFile));
        }))
    }

    fn render_heading(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (sorted, descending) = self.order;
        let title = |column: FileColumn, cx: &mut Context<Self>| {
            let arrow = if descending { Lucide::ArrowDown } else { Lucide::ArrowUp };
            line()
                .id(("sort", column as usize))
                .h_full()
                .w_full()
                .gap_1()
                .cursor_pointer()
                .hover(|s| s.text_color(cx.theme().foreground))
                .when(column == FileColumn::Size, |title| title.justify_end())
                .child(div().min_w_0().truncate().child(label(column)))
                .when(sorted == column, |title| title.child(Icon::new(arrow).xsmall().flex_none()))
                .on_click(cx.listener(move |this, _, _, cx| this.sort_by(column, cx)))
        };
        let line_color = cx.theme().border;
        let spare = self.columns.1;
        let mut heading = cells(title(FileColumn::Name, cx));
        for &(column, width) in &self.columns.0 {
            let edge = div()
                .id(("edge", column as usize))
                .absolute()
                .left(px(-GAP))
                .top_0()
                .w(px(GAP))
                .h_full()
                .flex()
                .justify_center()
                .items_center()
                .cursor_col_resize()
                .child(div().w(px(1.)).h(px(16.)).bg(line_color))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        if e.click_count == 2 {
                            this.change_list(cx, |list| {
                                list.widths.remove(&column);
                            });
                        } else {
                            let widest = (width + spare).max(NARROWEST);
                            this.resizing = Some(Resizing { column, from: e.position.x, width, widest, now: width });
                        }
                        cx.notify();
                    }),
                );
            heading = heading.child(
                div().relative().w(px(width)).h_full().flex_none().child(title(column, cx)).child(edge),
            );
        }
        let this = cx.entity();
        heading
            .id("heading")
            .flex_none()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .border_b_1()
            .border_color(line_color)
            .context_menu(move |menu, _, cx| Self::list_menu(&this, menu, cx))
    }

    // --- Drawing

    fn edit_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.typing = !self.typing;
        self.show_end();
        if let Some(listing) = self.listing.as_ref().filter(|_| self.typing) {
            let shown = sftp::shown(listing.path.as_bytes());
            self.path.update(cx, |path, cx| path.set_value(shown, window, cx));
        }
        // After this click, which would take the focus.
        let focus = if self.typing { self.path.focus_handle(cx) } else { self.focus.clone() };
        window.defer(cx, move |window, cx| focus.focus(window, cx));
        cx.notify();
    }

    /// The path, with every folder on the way to click.
    fn render_path(&self, cx: &mut Context<Self>) -> Div {
        let ready = self.ready();
        let edit = Button::new("edit-path").small().ghost().art(Art::Edit.draw(), ready).tooltip("Edit path").disabled(!ready);
        let edit = edit.selected(self.typing).on_click(cx.listener(|this, _, window, cx| this.edit_path(window, cx)));
        // As wide as the path is, so that the buttons go below before they would cover it.
        let bar = line().flex_auto().max_w_full().min_w(px(if self.typing { 400. } else { 240. })).gap_1();
        if self.typing {
            let field = div().flex_1().min_w_0().child(Input::new(&self.path).small().disabled(!ready)).on_key_down(
                cx.listener(|this, e: &KeyDownEvent, window, cx| {
                    if e.keystroke.key == "escape" {
                        this.edit_path(window, cx);
                    }
                }),
            );
            return bar.child(field).child(edit);
        }
        let steps = self.listing.as_ref().map(|l| steps(&l.path)).unwrap_or_default();
        let steps = steps.into_iter().enumerate().map(|(i, (name, to))| {
            line()
                .flex_none()
                .gap_0()
                .when(i > 1, |step| step.child(hint("/", cx)))
                .child(Button::new(("step", i)).small().ghost().label(name).disabled(!ready).on_click(
                    cx.listener(move |this, _, _, cx| this.go(to.clone(), cx)),
                ))
        });
        let steps = div().id("steps").min_w_0().flex().items_center().overflow_x_scroll().track_scroll(&self.steps).children(steps);
        bar.child(steps).child(edit.flex_none())
    }

    fn render_top(&self, cx: &mut Context<Self>) -> Div {
        let ready = self.ready();
        let chosen: Vec<_> = self.selected.iter().cloned().collect();
        let count = |label: &str| if chosen.is_empty() { label.to_owned() } else { format!("{label} ({})", chosen.len()) };
        let (from, this) = (chosen.clone(), cx.entity());
        let buttons = line()
            .flex_none()
            .child(Button::new("reload").small().ghost().art(Art::Refresh.draw(), ready).tooltip("Refresh").disabled(!ready).on_click(
                cx.listener(|this, _, _, cx| this.reload(cx)),
            ))
            .child(self.render_bookmarks(cx))
            .child(
                Button::new("upload").small().outline().art_label(Art::Upload, "Upload", ready).disabled(!ready).dropdown_caret(true).dropdown_menu(
                    move |menu, _, _| {
                        [("Files...", false), ("Folders...", true)].into_iter().fold(menu, |menu, (label, folders)| {
                            let this = this.clone();
                            menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                                this.update(cx, |this, cx| this.pick_upload(folders, window, cx));
                            }))
                        })
                    },
                ),
            )
            .child(
                Button::new("download").min_w(px(134.)).small().outline().art_label(Art::Download, count("Download"), ready && !chosen.is_empty()).disabled(!ready || chosen.is_empty())
                    .on_click(cx.listener(move |this, _, window, cx| this.download(from.clone(), window, cx))),
            );
        // "Download" has room for a number, or choosing files could move the list. In a narrow
        // window the buttons are below the path.
        line().flex_wrap().child(self.render_path(cx)).child(buttons)
    }

    fn render_row(&self, i: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(entry) = self.listing.as_ref().and_then(|l| l.entries.get(i)) else { return div().into_any_element() };
        let selected = self.selected.contains(&entry.path);
        let picture = file_picture(&entry.name, entry.kind == Kind::Folder, cx.theme().is_dark());
        let (menu, target) = (cx.entity(), entry.clone());
        let name = line()
            .min_w_0()
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, _| this.on_name = true))
            .child(picture)
            .child(div().min_w_0().truncate().child(entry.name.clone()))
            .when(entry.link, |name| {
                let (art, text) = if entry.broken {
                    (Art::BrokenLink, "Broken link")
                } else {
                    (Art::Link, "Link")
                };
                name.child(
                    div()
                        .id(("link", i))
                        .flex_none()
                        .child(art.draw())
                        .tooltip(move |window, cx| Tooltip::new(text).build(window, cx)),
                )
            });
        let folder = (entry.kind == Kind::Folder && self.asks.is_some()).then(|| entry.path.clone());
        let color = cx.theme().primary;
        let row = cells(name);
        self.columns.0.iter().fold(row, |row, &(column, width)| {
            let text: SharedString = match column {
                FileColumn::Name => SharedString::default(),
                FileColumn::Extension => extension(entry).to_owned().into(),
                FileColumn::Size if entry.kind == Kind::File => size(entry.size).into(),
                FileColumn::Size => SharedString::default(),
                FileColumn::Permissions => entry.permissions.clone().into(),
                FileColumn::Owner => entry.owner.clone().into(),
                FileColumn::Modified => entry.modified.and_then(local_time).unwrap_or_default().into(),
                FileColumn::Created => entry.created.and_then(local_time).unwrap_or_default().into(),
            };
            let cell = div().w(px(width)).flex_none().truncate().child(text);
            row.child(cell.when(column == FileColumn::Size, |cell| cell.text_right()))
        })
        .id(("file", i))
        .when_some(folder, |row, folder| {
            row.drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(color.opacity(0.35))).on_drop(cx.listener(
                move |this, paths: &ExternalPaths, _, _| this.upload(paths.paths().to_vec(), Some(folder.clone())),
            ))
        })
        .when(selected, |row| row.bg(color.opacity(0.22)))
        .when(!selected, |row| row.hover(|s| s.bg(cx.theme().list_hover)))
        .context_menu(move |popup, _, cx| {
            let this = menu.read(cx);
            // For everything selected, when it was opened on one of those.
            let paths: Vec<_> = match this.selected.contains(&target.path) {
                true => this.selected.iter().cloned().collect(),
                false => vec![target.path.clone()],
            };
            let (open, download, rename, delete, edit) = (menu.clone(), menu.clone(), menu.clone(), menu.clone(), menu.clone());
            let (new, about) = (menu.clone(), menu.clone());
            let chosen: HashSet<_> = paths.iter().cloned().collect();
            let file = target.path.clone();
            let (folder, from, entry) = (target.path.clone(), paths.clone(), target.clone());
            popup
                .when(target.kind == Kind::Folder, |popup| {
                    popup.item(PopupMenuItem::new("Open").on_click(move |_, _, cx| {
                        open.update(cx, |this, cx| this.go(folder.clone(), cx));
                    }))
                })
                .when(target.kind == Kind::File, |popup| {
                    popup.item(PopupMenuItem::new("Edit").disabled(paths.len() > 1).on_click(move |_, window, cx| {
                        edit.update(cx, |this, cx| this.edit(file.clone(), window, cx));
                    }))
                })
                .item(PopupMenuItem::new("Download...").on_click(move |_, window, cx| {
                    download.update(cx, |this, cx| this.download(from.clone(), window, cx));
                }))
                .item(PopupMenuItem::new("Rename...").disabled(paths.len() > 1).on_click(move |_, window, cx| {
                    let from = entry.path.clone();
                    rename.update(cx, |this, cx| {
                        this.ask_name(("Rename", "Rename"), &entry.name, window, cx, move |to| Ask::Rename { from: from.clone(), to });
                    });
                }))
                .separator()
                .map(|popup| Self::new_menu(&new, popup))
                .separator()
                .item(PopupMenuItem::new("Delete...").danger().on_click(move |_, window, cx| {
                    delete.update(cx, |this, cx| this.delete(paths.clone(), window, cx));
                }))
                .separator()
                .item(PopupMenuItem::new("Properties").on_click(move |_, window, cx| {
                    let list = about.read(cx).listing.iter().flat_map(|l| &l.entries);
                    let entries: Vec<_> = list.filter(|e| chosen.contains(&e.path)).cloned().collect();
                    if !entries.is_empty() {
                        dialogs::properties::open(about.clone(), entries, window, cx);
                    }
                }))
        })
        .into_any_element()
    }

    fn render_job(&self, job: &Job, cx: &mut Context<Self>) -> Div {
        let id = job.id;
        let limit = self.render_limit(job, cx);
        let button = |name: &'static str, label: &'static str| Button::new((name, id as usize)).xsmall().outline().label(label);
        let ask = |ask: fn(u64) -> Ask| cx.listener(move |this, _, _, _| this.ask(ask(id)));
        let stop = button("stop", "Stop").on_click(ask(Ask::Stop));
        let copies = job.task.copies();
        let pause = job.paused;
        let hold = button("pause", if pause { "Resume" } else { "Pause" })
            .on_click(cx.listener(move |this, _, _, _| this.ask(Ask::Pause { id, pause: !pause })));
        let state = line().flex_1().min_w_0();
        let state = match &job.state {
            State::Waiting => state
                .child(div().flex_1().child(hint(if pause { "Paused" } else { "Waiting" }, cx)))
                .when(copies, |state| state.child(limit).child(hold))
                .child(stop),
            State::Running => {
                let id = ("progress", id as usize);
                state
                    .child(self.render_progress(id, (job.done, job.total), job.pace, copies, pause, cx))
                    .when(copies, |state| state.child(limit).child(hold))
                    .child(stop)
            }
            State::Exists(names) => {
                let what = items(names.len(), names.first().map_or("", String::as_str));
                let verb = if names.len() == 1 { "exists" } else { "exist" };
                state
                    .child(div().flex_1().min_w_0().truncate().text_color(cx.theme().warning).child(format!("{what} {verb} already")))
                    .child(button("replace", "Replace").on_click(ask(|id| Ask::Decide { id, replace: true })))
                    .child(button("skip", "Keep existing").on_click(ask(|id| Ask::Decide { id, replace: false })))
                    .child(stop)
            }
            State::Done { left_out: 0 } => state.child(hint(format!("Done, {}", size(job.done)), cx)),
            State::Done { left_out } => state.child(hint(format!("Done, without {}", items(*left_out, "1 link or device")), cx)),
            State::Stopped if !copies => state.child(hint(format!("Stopped, {} {}", job.done, if job.task == Work::Delete { "deleted" } else { "changed" }), cx)),
            State::Stopped => state.child(hint("Stopped", cx)),
            State::Failed(why) => state.child(problem(why.clone(), cx).min_w_0()),
        };
        let icon = match job.task {
            Work::Upload => Art::Upload,
            Work::Download => Art::Download,
            Work::Delete => Art::Delete,
            Work::Permissions => Art::Lock,
        };
        line()
            .min_h(px(28.))
            .gap_3()
            .child(icon.draw())
            .child(div().w(self.name_width()).flex_none().truncate().child(job.name.clone()))
            .child(state)
    }

    /// A bar, and how much and how fast as far as there is room.
    fn render_progress(
        &self,
        id: (&'static str, usize),
        (done, total): (u64, u64),
        pace: Pace,
        bytes: bool,
        paused: bool,
        cx: &App,
    ) -> Div {
        let count = |n: u64| if bytes { size(n) } else { n.to_string() };
        // Counting the files of a large folder takes a moment.
        let part = if total == 0 { 0. } else { done as f32 / total as f32 };
        let speed = if bytes && pace.speed > 0 { format!("{}/s", size(pace.speed)) } else { String::new() };
        let time = if paused { "Paused".into() } else { pace.left.map(left).unwrap_or_default() };
        let cell = |text: String, width: f32| hint(text, cx).w(px(width)).flex_none().truncate();
        line()
            .flex_1()
            .min_w_0()
            .gap_3()
            .relative()
            .map(|line| match self.is_wide() {
                true => line
                    .child(div().flex_1().min_w_0().child(Progress::new(id).value(part.min(1.) * 100.)))
                    .child(cell(format!("{} of {}", count(done), count(total)), 150.)),
                // Above the numbers.
                false => line
                    .h(px(34.))
                    .pt(px(8.))
                    .child(div().absolute().top_0().left_0().right_0().child(Progress::new(id).value(part.min(1.) * 100.)))
                    .child(div().flex_1()),
            })
            .when(bytes, |line| line.child(cell(speed, 75.)))
            .child(cell(time, 85.))
    }

    /// Whether there is room for everything beside each other.
    fn is_wide(&self) -> bool {
        self.width >= px(860.)
    }

    fn name_width(&self) -> Pixels {
        px(if self.is_wide() { 220. } else { 100. })
    }

    /// To choose how fast something is copied.
    fn render_limit(&self, job: &Job, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (this, id, now) = (cx.entity(), job.id, job.limit);
        Button::new(("limit", id as usize)).xsmall().ghost().label(speed(now)).tooltip("Speed limit").dropdown_caret(true).dropdown_menu(
            move |menu, _, _| {
                let other = this.clone();
                LIMITS
                    .into_iter()
                    .fold(menu, |menu, limit| {
                        let this = this.clone();
                        menu.item(PopupMenuItem::new(speed(limit)).checked(limit == now).on_click(move |_, _, cx| {
                            this.read(cx).ask(Ask::Limit { id, limit });
                        }))
                    })
                    .item(PopupMenuItem::new("Other...").on_click(move |_, window, cx| {
                        let (this, now) = (other.clone(), if now == 0 { String::new() } else { (now >> 10).to_string() });
                        dialogs::ask_text("Speed limit", "Set", "KB per second", &now, window, cx, move |text, window, cx| {
                            let limit = dialogs::settings::speed_limit(text)?;
                            this.read(cx).ask(Ask::Limit { id, limit: u64::from(limit) << 10 });
                            window.close_dialog(cx);
                            Ok(())
                        });
                    }))
            },
        )
    }

    fn render_edit(&self, i: usize, edit: &Edit, cx: &mut Context<Self>) -> Div {
        let button = |name: &'static str, label: &'static str| Button::new((name, i)).xsmall().outline().label(label);
        let change = |f: fn(&mut Edit)| {
            let local = edit.local.clone();
            cx.listener(move |this, _, _, cx| {
                this.edits.iter_mut().filter(|e| e.local == local).for_each(f);
                cx.notify();
            })
        };
        let state = line().flex_1().min_w_0();
        let state = match &edit.state {
            editing::State::Opening | editing::State::Uploading(_) => {
                let ((done, total), ticket, local) = (edit.done, edit.ticket, edit.local.clone());
                let text = if edit.state == editing::State::Opening { "Opening" } else { "Uploading" };
                state
                    .child(hint(text, cx).w(px(70.)).flex_none())
                    .child(self.render_progress(("edit-progress", i), (done, total), edit.pace, true, false, cx))
                    .child(button("stop-edit", "Stop").on_click(cx.listener(move |this, _, _, _| {
                        this.edits.iter_mut().filter(|e| e.local == local).for_each(|e| e.stopped = true);
                        this.ask(Ask::StopEdit(ticket));
                    })))
            }
            editing::State::Open => {
                let text = match (edit.is_unsent(), edit.uploaded) {
                    (true, _) => "Changed",
                    (false, true) => "Uploaded",
                    (false, false) => "In the editor",
                };
                state.child(hint(text, cx).flex_1())
            }
            editing::State::Changed(now) => {
                let (text, label) = match now {
                    Some(_) => ("It was changed on the server", "Replace"),
                    None => ("It is no longer on the server", "Upload"),
                };
                state.child(div().flex_1().min_w_0().truncate().text_color(cx.theme().warning).child(text)).child(
                    button("overwrite", label).on_click(change(|e| {
                        // Only over the version that was just mentioned.
                        if let editing::State::Changed(now) = e.state {
                            e.server = now;
                            e.retry();
                        }
                    })),
                )
            }
            editing::State::Failed(why) => state
                .child(problem(why.clone(), cx).flex_1().min_w_0())
                .child(button("again", "Try again").on_click(change(Edit::retry))),
        };
        let local = edit.local.clone();
        let done = button("done", "Done").disabled(matches!(edit.state, editing::State::Opening | editing::State::Uploading(_)));
        line()
            .min_h(px(28.))
            .gap_3()
            .child(Art::Edit.draw())
            .child(div().w(self.name_width()).flex_none().truncate().child(edit.name.clone()))
            .child(state.child(done.on_click(cx.listener(move |this, _, window, cx| this.stop_editing(&local, window, cx)))))
    }

    fn render_jobs(&self, cx: &mut Context<Self>) -> Option<Div> {
        if self.jobs.is_empty() && self.edits.is_empty() {
            return None;
        }
        let edits: Vec<_> = self.edits.iter().enumerate().map(|(i, edit)| self.render_edit(i, edit, cx)).collect();
        // The newest first, so that it is in sight.
        let jobs: Vec<_> = self.jobs.iter().rev().map(|job| self.render_job(job, cx)).collect();
        let ended = self.jobs.iter().any(|j| j.state.ended());
        let clear = Button::new("clear").xsmall().ghost().icon(IconName::Close).tooltip("Clear finished").disabled(!ended).on_click(
            cx.listener(|this, _, _, cx| {
                // Also when there is no connection to ask.
                this.jobs.retain(|j| !j.state.ended());
                this.ask(Ask::Clear);
                cx.notify();
            }),
        );
        let list = div().flex().flex_col().pr(px(20.)).children(edits).children(jobs);
        Some(
            line()
                .items_start()
                .flex_none()
                .pt_2()
                .border_t_1()
                .border_color(cx.theme().border)
                .text_sm()
                .child(div().id("jobs").flex_1().min_w_0().max_h(px(150.)).child(list).overflow_y_scrollbar())
                .when(!self.jobs.is_empty(), |line| line.child(clear)),
        )
    }
}

/// Hears the mouse everywhere, also beyond the window while a button is held.
fn follow_mouse(this: &Entity<FilesView>) -> impl IntoElement + use<> {
    let (moved, released) = (this.clone(), this.clone());
    canvas(|_, _, _| (), move |_, _, window, _| {
        window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
            if phase.capture() {
                moved.update(cx, |this, cx| this.moved(e, cx));
            }
        });
        window.on_mouse_event(move |e: &MouseUpEvent, phase, _, cx| {
            if phase.capture() && e.button == MouseButton::Left {
                released.update(cx, |this, cx| this.released(cx));
            }
        });
    })
    .absolute()
    .size_0()
}

/// Starts the chosen editor with a file.
fn launch(file: &Path, window: &mut Window, cx: &mut App) {
    let Some(editor) = Shared::settings(cx).editor.clone() else { return };
    if let Err(e) = std::process::Command::new(&editor).arg(file).spawn() {
        window.push_notification(Notification::error(format!("{} could not be started: {e}", editor.display())), cx);
    }
}

/// Removes the copy on this PC, unless it has changes that are nowhere else.
fn forget(edit: &Edit) {
    if !edit.is_unsent() {
        let _ = std::fs::remove_file(&edit.local);
        if let Some(folder) = edit.local.parent() {
            let _ = std::fs::remove_dir(folder);
        }
    }
}

/// The heading and every row.
fn cells(name: impl IntoElement) -> Div {
    line().h(px(ROW)).w_full().px_2().gap(px(GAP)).child(line().flex_1().min_w_0().h_full().child(name))
}

impl Render for FilesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut wanted = Shared::settings(cx).file_list.clone();
        if let Some(r) = &self.resizing {
            wanted.widths.insert(r.column, r.now);
        }
        let width = window.viewport_size().width;
        if std::mem::replace(&mut self.width, width) != width {
            self.show_end();
        }
        // Without the space at the sides.
        self.columns = fit(&wanted, f32::from(width) - 32.);
        if self.order != (wanted.sort, wanted.descending) {
            self.order = (wanted.sort, wanted.descending);
            if let Some(listing) = &mut self.listing {
                sort(&mut listing.entries, wanted.sort, wanted.descending);
            }
        }
        let page = column().id("files").relative().track_focus(&self.focus).size_full().p_2().gap_2();
        let page = page.on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
            if !this.focus.is_focused(window) {
                return;
            }
            match e.keystroke.key.as_str() {
                "a" if e.keystroke.modifiers.control => this.select_all(cx),
                "delete" if this.ready() && !e.keystroke.modifiers.modified() && !this.selected.is_empty() => {
                    this.delete(this.selected.iter().cloned().collect(), window, cx);
                }
                _ => {}
            }
        }));
        let page = page.child(self.render_top(cx));
        let page = page.when(self.resizing.is_some(), |page| page.cursor_col_resize());
        let page = page.when(self.pressed.is_some() || self.band.is_some() || self.resizing.is_some(), |page| {
            page.child(follow_mouse(&cx.entity()))
        });
        let count = self.listing.as_ref().map_or(0, |l| l.entries.len());
        let heading = self.render_heading(cx);
        let frame = self.band.as_ref().filter(|b| b.drawn).map(|band| {
            let shift = self.scroll.0.borrow().base_handle.offset();
            let to = self.in_list(band.mouse);
            let (color, from) = (cx.theme().primary, band.from.min(&to) + shift);
            let size = band.from.max(&to) - band.from.min(&to);
            div()
                .absolute()
                .left(from.x)
                .top(from.y)
                .w(size.x)
                .h(size.y)
                .border_1()
                .border_color(color.opacity(0.6))
                .bg(color.opacity(0.1))
        });
        let this = cx.entity();
        let list = uniform_list("files", count, move |range, _, cx| {
            range.map(|i| this.update(cx, |this, cx| this.render_row(i, cx))).collect()
        })
        .track_scroll(&self.scroll)
        .size_full();
        let area = div()
            .id("drop")
            .relative()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col();
        let area = match (&self.problem, count) {
            (Some(why), _) => area.child(problem(why.clone(), cx).px_2()),
            (None, 0) => area.child(heading).child(hint(if self.waiting.is_some() { "Opening..." } else if self.listing.is_some() { "This folder is empty." } else { "" }, cx).p_2()),
            _ => area
                .child(heading)
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .overflow_hidden()
                        .text_sm()
                        .child(div().size_full().child(list).on_mouse_down(MouseButton::Left, cx.listener(Self::click)))
                        .children(frame)
                        .vertical_scrollbar(&self.scroll),
                ),
        };
        let color = cx.theme().primary;
        let area = area.when(self.asks.is_some() && self.listing.is_some(), |area| {
            area.drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(color.opacity(0.15)))
                .on_drop(cx.listener(|this, paths: &ExternalPaths, _, _| this.upload(paths.paths().to_vec(), None)))
        });
        // Beside the files, which have menus of their own.
        let (this, ready) = (cx.entity(), self.ready());
        let area = area.context_menu(move |menu, _, _| if ready { Self::new_menu(&this, menu) } else { menu });
        page.child(area).children(self.render_jobs(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_are_short() {
        let shown = [0, 1023, 1024, 1_048_575, 5_400_000, 3 << 40].map(size);
        assert_eq!(shown, ["0 bytes", "1023 bytes", "1.0 KB", "1.0 MB", "5.1 MB", "3.0 TB"]);
    }
}

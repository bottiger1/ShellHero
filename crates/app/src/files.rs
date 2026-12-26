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
    AnyElement, AnyWindowHandle, App, Context, Div, Entity, ExternalPaths, FocusHandle, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, PathPromptOptions, Pixels, Point, Render, SharedString, Subscription, Task,
    UniformListScrollHandle, Window,
    assets::IconName as Lucide,
    component::{
        ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        input::{Input, InputEvent, InputState},
        menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem},
        notification::Notification,
        progress::Progress,
        scroll::ScrollableElement as _,
        tooltip::Tooltip,
    },
    div, prelude::*, px, uniform_list,
};
use sshtabs_core::{
    ssh::sftp::{self, Ask, Entry, Job, Kind, Listing, RemotePath, Saved, Source, State, Told},
    store::new_id,
};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use crate::{
    dialogs::{self, column, hint, line, problem},
    drag_out,
    editing::{self, Edit, version},
    platform::local_time,
    shared::{self, Shared},
};

/// The owner and permissions are left out of windows narrower than this.
const WIDE: Pixels = px(800.);

/// Such as "1.2 MB".
fn size(bytes: u64) -> String {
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

/// Folders first, then by name.
fn sort(entries: &mut [Entry]) {
    entries.sort_by_cached_key(|e| (e.kind != Kind::Folder, e.name.to_lowercase(), e.path.clone()));
}

fn items(n: usize, one: &str) -> String {
    if n == 1 { one.to_owned() } else { format!("{n} items") }
}

/// The left button went down on a file.
struct Pressed {
    at: Point<Pixels>,
    /// Selects only this one if nothing is dragged.
    alone: Option<RemotePath>,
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
    waiting: Option<u64>,
    tickets: u64,
    selected: HashSet<RemotePath>,
    jobs: Vec<Job>,
    edits: Vec<Edit>,
    /// Where files are while they are edited. Made when needed.
    folder: Option<PathBuf>,
    pressed: Option<Pressed>,
    /// Drags that may still be copying.
    dragged: Vec<Arc<AtomicBool>>,
    path: Entity<InputState>,
    scroll: UniformListScrollHandle,
    /// Shared with the tab.
    focus: FocusHandle,
    window: AnyWindowHandle,
    _typed: Subscription,
    _receive: Task<()>,
    _watch: Task<()>,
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
            tickets: 0,
            selected: HashSet::new(),
            jobs: Vec::new(),
            edits: Vec::new(),
            folder: None,
            pressed: None,
            dragged: Vec::new(),
            path,
            scroll: UniformListScrollHandle::new(),
            focus,
            window: window.window_handle(),
            _typed: typed,
            _receive: Task::ready(()),
            _watch: Task::ready(()),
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
        cx.notify();
    }

    /// What closing would end, if anything.
    pub fn warning(&self) -> Option<String> {
        let copying = self.asks.is_some()
            && (self.jobs.iter().any(|j| !j.state.ended())
                || self.dragged.iter().any(|d| d.load(Ordering::Relaxed))
                || self.edits.iter().any(|e| matches!(e.state, editing::State::Uploading(_))));
        let names = |unsent: bool| {
            let names: Vec<_> = self.edits.iter().filter(|e| e.is_unsent() == unsent).map(|e| e.name.as_str()).collect();
            names.first().map(|first| items(names.len(), first))
        };
        if copying {
            Some("Files are still being copied. Closing stops that.".into())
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
        let path = self.listing.as_ref().map_or_else(|| RemotePath::from(""), |l| l.path.clone());
        self.go(path, cx);
    }

    pub fn lost(&mut self, cx: &mut Context<Self>) {
        self.asks = None;
        self.source = None;
        self.waiting = None;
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
    pub fn end(&mut self) {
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
                if self.waiting != Some(ticket) {
                    return;
                }
                self.waiting = None;
                match result {
                    Ok(mut listing) => {
                        sort(&mut listing.entries);
                        if self.listing.as_ref().is_none_or(|l| l.path != listing.path) {
                            self.scroll = UniformListScrollHandle::new();
                        }
                        let there: HashSet<_> = listing.entries.iter().map(|e| &e.path).collect();
                        self.selected.retain(|p| there.contains(p));
                        self.listing = Some(listing);
                    }
                    // The user's own folder does not have to exist.
                    Err(_) if self.listing.is_none() && self.tickets == 1 => self.go(RemotePath::from("/"), cx),
                    Err(e) if self.listing.is_none() => self.problem = Some(e),
                    Err(e) => window.push_notification(Notification::error(e), cx),
                }
                if let Some(listing) = &self.listing {
                    let shown = sftp::shown(listing.path.as_bytes());
                    self.path.update(cx, |path, cx| path.set_value(shown, window, cx));
                }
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

    fn ask(&self, ask: Ask) {
        if let Some(asks) = &self.asks {
            let _ = asks.send(ask);
        }
    }

    fn go(&mut self, path: RemotePath, cx: &mut Context<Self>) {
        if self.asks.is_none() {
            return;
        }
        self.tickets += 1;
        self.waiting = Some(self.tickets);
        self.ask(Ask::List { path, ticket: self.tickets });
        cx.notify();
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        // On the way to another folder, which is read fresh anyway.
        if self.waiting.is_none()
            && let Some(listing) = &self.listing
        {
            self.go(listing.path.clone(), cx);
        }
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
        let folder = self.folder.get_or_insert_with(|| std::env::temp_dir().join(format!("SshTabs-{}", new_id())));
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
                window.push_notification(Notification::error(format!("{}: {e}", edit.name)), cx);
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

    fn click(&mut self, i: usize, e: &MouseDownEvent, cx: &mut Context<Self>) {
        let Some(entry) = self.listing.as_ref().and_then(|l| l.entries.get(i)).cloned() else { return };
        self.pressed = None;
        if e.click_count == 2 && !e.modifiers.control {
            if entry.kind == Kind::Folder {
                self.go(entry.path, cx);
            }
            return;
        }
        let selected = self.selected.contains(&entry.path);
        if e.modifiers.control {
            if !self.selected.remove(&entry.path) {
                self.selected.insert(entry.path);
            }
        } else {
            // Those that are selected may be dragged together.
            self.pressed = Some(Pressed { at: e.position, alone: selected.then(|| entry.path.clone()) });
            if !selected {
                self.selected = HashSet::from([entry.path]);
            }
        }
        cx.notify();
    }

    fn released(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(Pressed { alone: Some(path), .. }) = self.pressed.take() {
            self.selected = HashSet::from([path]);
            cx.notify();
        }
    }

    /// Drags what is selected, once the mouse has moved far enough.
    fn moved(&mut self, e: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(pressed) = &self.pressed else { return };
        if e.pressed_button != Some(MouseButton::Left) {
            self.pressed = None;
            return;
        }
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

    fn change_bookmarks(&self, cx: &mut App, f: impl FnOnce(&mut Vec<String>)) {
        let saved = Shared::change(cx, |store| {
            if let Some(server) = store.servers.iter_mut().find(|s| s.id == self.server) {
                f(&mut server.bookmarks);
            }
        });
        if let Err(e) = saved {
            crate::alert(&e, cx);
        }
    }

    fn render_bookmarks(&self, ready: bool, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let bookmarks = Shared::get(cx).store.server(&self.server).map(|s| s.bookmarks.clone());
        // A path that is not text cannot be saved.
        let here = self.listing.as_ref().and_then(|l| String::from_utf8(l.path.as_bytes().to_vec()).ok());
        let marked = here.as_ref().is_some_and(|h| bookmarks.iter().flatten().any(|b| b == h));
        let possible = here.is_some() && bookmarks.is_some();
        let this = cx.entity();
        let icon = Icon::new(Lucide::Bookmark).when(marked, |icon| icon.text_color(cx.theme().success));
        Button::new("bookmarks").small().ghost().icon(icon).tooltip("Bookmarks").disabled(!ready).dropdown_menu(move |menu, _, _| {
            let menu = bookmarks.iter().flatten().fold(menu, |menu, path| {
                let (this, to) = (this.clone(), path.clone());
                menu.item(PopupMenuItem::new(sftp::shown(path.as_bytes())).checked(here.as_ref() == Some(path)).on_click(
                    move |_, _, cx| this.update(cx, |this, cx| this.go(RemotePath::from(to.as_str()), cx)),
                ))
            });
            let (this, here) = (this.clone(), here.clone());
            let label = if marked { "Remove this folder" } else { "Add this folder" };
            menu.when(bookmarks.iter().any(|b| !b.is_empty()), |menu| menu.separator()).item(
                PopupMenuItem::new(label).disabled(!possible).on_click(move |_, _, cx| {
                    let Some(here) = here.clone() else { return };
                    this.update(cx, |this, cx| {
                        this.change_bookmarks(cx, |all| {
                            all.retain(|b| *b != here);
                            if !marked {
                                all.push(here);
                                all.sort_by_key(|b| b.to_lowercase());
                            }
                        });
                        cx.notify();
                    });
                }),
            )
        })
    }

    // --- Drawing

    fn render_top(&self, cx: &mut Context<Self>) -> Div {
        let ready = self.asks.is_some() && self.listing.is_some();
        let at_top = self.listing.as_ref().is_none_or(|l| l.path.as_bytes() == b"/");
        let chosen: Vec<_> = self.selected.iter().cloned().collect();
        let count = |label: &str| if chosen.is_empty() { label.to_owned() } else { format!("{label} ({})", chosen.len()) };
        let (from, gone, this) = (chosen.clone(), chosen.clone(), cx.entity());
        line()
            .child(Button::new("up").small().ghost().icon(Lucide::ArrowUp).tooltip("Up").disabled(!ready || at_top).on_click(
                cx.listener(|this, _, _, cx| {
                    if let Some(listing) = &this.listing {
                        this.go(sftp::parent(&listing.path), cx);
                    }
                }),
            ))
            .child(div().flex_1().min_w_0().child(Input::new(&self.path).small().disabled(!ready)))
            .child(self.render_bookmarks(ready, cx))
            .child(Button::new("reload").small().ghost().icon(Lucide::RefreshCw).tooltip("Refresh").disabled(!ready).on_click(
                cx.listener(|this, _, _, cx| this.reload(cx)),
            ))
            .child(Button::new("folder").small().outline().icon(Lucide::FolderPlus).label("New folder").disabled(!ready).on_click(
                cx.listener(|this, _, window, cx| this.ask_name(("New folder", "Create"), "", window, cx, Ask::MakeFolder)),
            ))
            .child(
                Button::new("upload").small().outline().icon(Lucide::Upload).label("Upload").disabled(!ready).dropdown_caret(true).dropdown_menu(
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
                Button::new("download").small().outline().icon(Lucide::Download).label(count("Download")).disabled(!ready || chosen.is_empty())
                    .on_click(cx.listener(move |this, _, window, cx| this.download(from.clone(), window, cx))),
            )
            .child(
                Button::new("delete").small().danger().label(count("Delete")).disabled(!ready || chosen.is_empty())
                    .on_click(cx.listener(move |this, _, window, cx| this.delete(gone.clone(), window, cx))),
            )
    }

    fn render_row(&self, i: usize, wide: bool, cx: &mut Context<Self>) -> AnyElement {
        let Some(entry) = self.listing.as_ref().and_then(|l| l.entries.get(i)) else { return div().into_any_element() };
        let selected = self.selected.contains(&entry.path);
        let icon = if entry.kind == Kind::Folder { Lucide::Folder } else { Lucide::File };
        let (pick, menu, target) = (entry.path.clone(), cx.entity(), entry.clone());
        let name = line()
            .min_w_0()
            .child(Icon::new(icon).small().text_color(cx.theme().muted_foreground))
            .child(div().min_w_0().truncate().child(entry.name.clone()))
            .when(entry.link, |name| {
                let (icon, color, text) = if entry.broken {
                    (Lucide::Unlink, cx.theme().danger, "Broken link")
                } else {
                    (Lucide::Link, cx.theme().muted_foreground, "Link")
                };
                name.child(
                    div()
                        .id(("link", i))
                        .flex_none()
                        .child(Icon::new(icon).xsmall().text_color(color))
                        .tooltip(move |window, cx| Tooltip::new(text).build(window, cx)),
                )
            });
        let folder = (entry.kind == Kind::Folder && self.asks.is_some()).then(|| entry.path.clone());
        let color = cx.theme().primary;
        let shown = Columns {
            size: if entry.kind == Kind::File { size(entry.size).into() } else { SharedString::default() },
            permissions: entry.permissions.clone().into(),
            owner: entry.owner.clone().into(),
            modified: entry.modified.and_then(local_time).unwrap_or_default().into(),
        };
        cells(
            Checkbox::new(("pick", i)).checked(selected).on_click(cx.listener(move |this, on, _, cx| {
                if *on {
                    this.selected.insert(pick.clone());
                } else {
                    this.selected.remove(&pick);
                }
                cx.notify();
            })),
            columns(name, shown, wide)
                .id(("name", i))
                .on_mouse_down(MouseButton::Left, cx.listener(move |this, e, _, cx| this.click(i, e, cx))),
        )
        .id(("file", i))
        .when_some(folder, |row, folder| {
            row.drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(color.opacity(0.35))).on_drop(cx.listener(
                move |this, paths: &ExternalPaths, _, _| this.upload(paths.paths().to_vec(), Some(folder.clone())),
            ))
        })
        .when(selected, |row| row.bg(cx.theme().list_active))
        .when(!selected, |row| row.hover(|s| s.bg(cx.theme().list_hover)))
        .context_menu(move |popup, _, cx| {
            let this = menu.read(cx);
            // For everything selected, when it was opened on one of those.
            let paths: Vec<_> = match this.selected.contains(&target.path) {
                true => this.selected.iter().cloned().collect(),
                false => vec![target.path.clone()],
            };
            let (open, download, rename, delete, edit) = (menu.clone(), menu.clone(), menu.clone(), menu.clone(), menu.clone());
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
                .item(PopupMenuItem::new("Delete...").danger().on_click(move |_, window, cx| {
                    delete.update(cx, |this, cx| this.delete(paths.clone(), window, cx));
                }))
        })
        .into_any_element()
    }

    fn render_job(&self, job: &Job, cx: &mut Context<Self>) -> Div {
        let id = job.id;
        let button = |name: &'static str, label: &'static str| Button::new((name, id as usize)).xsmall().outline().label(label);
        let ask = |ask: fn(u64) -> Ask| cx.listener(move |this, _, _, _| this.ask(ask(id)));
        let stop = button("stop", "Stop").on_click(ask(Ask::Stop));
        let state = line().flex_1().min_w_0();
        let state = match &job.state {
            State::Waiting => state.child(div().flex_1().child(hint("Waiting", cx))).child(stop),
            State::Running => {
                // Counting the files of a large folder takes a moment.
                let part = if job.total == 0 { 0. } else { job.done as f32 / job.total as f32 };
                state
                    .child(div().flex_1().min_w_0().child(Progress::new(("progress", id as usize)).value(part.min(1.) * 100.)))
                    .child(hint(format!("{} of {}", size(job.done), size(job.total)), cx).w(px(170.)).flex_none())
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
            State::Stopped => state.child(hint("Stopped", cx)),
            State::Failed(why) => state.child(problem(why.clone(), cx).min_w_0()),
        };
        let icon = if job.upload { Lucide::ArrowUp } else { Lucide::ArrowDown };
        line()
            .min_h(px(28.))
            .gap_3()
            .child(Icon::new(icon).small().text_color(cx.theme().muted_foreground))
            .child(div().w(px(220.)).flex_none().truncate().child(job.name.clone()))
            .child(state)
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
            editing::State::Opening => state.child(hint("Opening", cx).flex_1()),
            editing::State::Uploading(_) => state.child(hint("Uploading", cx).flex_1()),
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
            .child(Icon::new(Lucide::Pencil).small().text_color(cx.theme().muted_foreground))
            .child(div().w(px(220.)).flex_none().truncate().child(edit.name.clone()))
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

/// What is shown beside a name.
struct Columns {
    size: SharedString,
    permissions: SharedString,
    owner: SharedString,
    modified: SharedString,
}

/// The heading and every row.
fn cells(first: impl IntoElement, rest: impl IntoElement) -> Div {
    line().h(px(28.)).w_full().px_2().gap_3().child(div().w(px(20.)).flex_none().child(first)).child(rest)
}

fn columns(name: impl IntoElement, shown: Columns, wide: bool) -> Div {
    line()
        .flex_1()
        .min_w_0()
        .h_full()
        .gap_3()
        .child(div().flex_1().min_w_0().child(name))
        .child(div().w(px(80.)).flex_none().text_right().child(shown.size))
        .when(wide, |line| {
            line.child(div().w(px(100.)).flex_none().child(shown.permissions))
                .child(div().w(px(130.)).flex_none().truncate().child(shown.owner))
        })
        // Room for the scrollbar too.
        .child(div().w(px(150.)).flex_none().child(shown.modified))
}

impl Render for FilesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let wide = window.viewport_size().width >= WIDE;
        let page = column().id("files").track_focus(&self.focus).size_full().p_2().gap_2().child(self.render_top(cx));
        let count = self.listing.as_ref().map_or(0, |l| l.entries.len());
        let every = count > 0 && self.selected.len() == count;
        let heading = cells(
            Checkbox::new("every").checked(every).disabled(count == 0).on_click(cx.listener(|this, on, _, cx| {
                let all = this.listing.iter().flat_map(|l| &l.entries).map(|e| e.path.clone());
                this.selected = if *on { all.collect() } else { HashSet::new() };
                cx.notify();
            })),
            columns(
                "Name",
                Columns { size: "Size".into(), permissions: "Permissions".into(), owner: "Owner".into(), modified: "Modified".into() },
                wide,
            ),
        )
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .border_b_1()
        .border_color(cx.theme().border);
        let this = cx.entity();
        let list = uniform_list("files", count, move |range, _, cx| {
            range.map(|i| this.update(cx, |this, cx| this.render_row(i, wide, cx))).collect()
        })
        .track_scroll(&self.scroll)
        .size_full();
        let area = div()
            .id("drop")
            .relative()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .on_mouse_move(cx.listener(Self::moved))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::released));
        let area = match (&self.problem, count) {
            (Some(why), _) => area.child(problem(why.clone(), cx).px_2()),
            (None, 0) => area.child(heading).child(hint(if self.waiting.is_some() { "Opening..." } else if self.listing.is_some() { "This folder is empty." } else { "" }, cx).p_2()),
            _ => area
                .child(heading)
                .child(div().relative().flex_1().min_h_0().text_sm().child(list).vertical_scrollbar(&self.scroll)),
        };
        let color = cx.theme().primary;
        let area = area.when(self.asks.is_some() && self.listing.is_some(), |area| {
            area.drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(color.opacity(0.15)))
                .on_drop(cx.listener(|this, paths: &ExternalPaths, _, _| this.upload(paths.paths().to_vec(), None)))
        });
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

    #[test]
    fn folders_come_first() {
        let entry = |name: &str, kind| Entry {
            path: name.into(),
            name: name.into(),
            kind,
            link: false,
            broken: false,
            size: 0,
            modified: None,
            permissions: String::new(),
            owner: String::new(),
        };
        let mut all = [entry("b", Kind::File), entry("A", Kind::File), entry("z", Kind::Folder), entry("C", Kind::Folder)];
        sort(&mut all);
        assert_eq!(all.map(|e| e.name), ["C", "z", "A", "b"]);
    }
}

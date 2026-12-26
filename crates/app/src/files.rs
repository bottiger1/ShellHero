//! The tab with the files of one connected server.

use std::{collections::HashSet, path::PathBuf};

use gpui_kit::{
    AnyElement, App, Context, Div, Entity, ExternalPaths, FocusHandle, MouseButton, MouseDownEvent, PathPromptOptions, Render,
    SharedString, Subscription, Task, UniformListScrollHandle, WeakEntity, Window,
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
    },
    div, prelude::*, px, uniform_list,
};
use sshtabs_core::ssh::{
    Command,
    sftp::{self, Ask, Entry, Job, Kind, Listing, RemotePath, State, Told},
};
use tokio::sync::mpsc::UnboundedSender;

use crate::{
    dialogs::{self, column, hint, line, problem},
    platform::local_time,
    tab::{Status, TabEvent, TabView},
};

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

pub struct FilesView {
    /// Weak, or this tab would keep a closed connection open.
    terminal: WeakEntity<TabView>,
    title: SharedString,
    /// Nothing while there is no connection.
    asks: Option<UnboundedSender<Ask>>,
    /// Why there are no files to see.
    problem: Option<String>,
    listing: Option<Listing>,
    /// The number of the listing being waited for.
    waiting: Option<u64>,
    tickets: u64,
    selected: HashSet<RemotePath>,
    jobs: Vec<Job>,
    path: Entity<InputState>,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    _receive: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl FilesView {
    pub fn new(terminal: &Entity<TabView>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let path = dialogs::text("", "Folder", window, cx);
        let subscriptions = vec![
            cx.subscribe_in(&path, window, |this, path, e: &InputEvent, window, cx| {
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
            }),
            cx.subscribe_in(terminal, window, |this, terminal, e: &TabEvent, window, cx| {
                if let TabEvent::Changed = e {
                    this.title = terminal.read(cx).title();
                    this.follow(window, cx);
                    cx.notify();
                }
            }),
        ];
        let mut this = Self {
            terminal: terminal.downgrade(),
            title: terminal.read(cx).title(),
            asks: None,
            problem: None,
            listing: None,
            waiting: None,
            tickets: 0,
            selected: HashSet::new(),
            jobs: Vec::new(),
            path,
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
            _receive: Task::ready(()),
            _subscriptions: subscriptions,
        };
        this.follow(window, cx);
        this
    }

    pub fn title(&self) -> SharedString {
        format!("{} files", self.title).into()
    }

    pub fn is_for(&self, terminal: &Entity<TabView>) -> bool {
        self.terminal.entity_id() == terminal.entity_id()
    }

    /// Whether closing it would end something.
    pub fn is_busy(&self) -> bool {
        self.asks.is_some() && self.jobs.iter().any(|j| !j.state.ended())
    }

    pub fn take_focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    /// Starts when the terminal is connected, also after connecting again.
    fn follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(terminal) = self.terminal.upgrade() else { return };
        let connected = matches!(terminal.read(cx).status, Status::Connected { .. });
        if !connected {
            self.lost("Not connected.", cx);
        } else if self.asks.is_none() {
            self.start(&terminal, window, cx);
        }
    }

    fn start(&mut self, terminal: &Entity<TabView>, window: &mut Window, cx: &mut Context<Self>) {
        let (files, desk) = sftp::files();
        terminal.read(cx).session(Command::Files(desk));
        self.asks = Some(files.asks);
        self.problem = None;
        let mut told = files.told;
        self._receive = cx.spawn_in(window, async move |this, cx| {
            while let Some(message) = told.recv().await {
                if this.update_in(cx, |this, window, cx| this.receive(message, window, cx)).is_err() {
                    return;
                }
            }
            let _ = this.update(cx, |this, cx| this.lost("The connection was lost.", cx));
        });
        let path = self.listing.as_ref().map_or_else(|| RemotePath::from(""), |l| l.path.clone());
        self.go(path, cx);
    }

    fn lost(&mut self, why: &str, cx: &mut Context<Self>) {
        // A reason that is there already is better.
        self.problem.get_or_insert_with(|| why.into());
        self.asks = None;
        self.waiting = None;
        for job in self.jobs.iter_mut().filter(|j| !j.state.ended()) {
            job.state = State::Failed("The connection was lost.".into());
        }
        cx.notify();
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
                    Err(_) if self.listing.is_none() && ticket == 1 => self.go(RemotePath::from("/"), cx),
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

    fn upload(&self, from: Vec<PathBuf>) {
        if let Some(listing) = self.listing.as_ref().filter(|_| !from.is_empty()) {
            self.ask(Ask::Upload { from, to: listing.path.clone() });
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
        if e.click_count == 2 && !e.modifiers.control {
            if entry.kind == Kind::Folder {
                self.go(entry.path, cx);
            }
            return;
        }
        if e.modifiers.control {
            if !self.selected.remove(&entry.path) {
                self.selected.insert(entry.path);
            }
        } else {
            self.selected = HashSet::from([entry.path]);
        }
        cx.notify();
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

    fn render_row(&self, i: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(entry) = self.listing.as_ref().and_then(|l| l.entries.get(i)) else { return div().into_any_element() };
        let selected = self.selected.contains(&entry.path);
        let icon = if entry.kind == Kind::Folder { Lucide::Folder } else { Lucide::File };
        let (pick, menu, target) = (entry.path.clone(), cx.entity(), entry.clone());
        let name = line()
            .min_w_0()
            .child(Icon::new(icon).small().text_color(cx.theme().muted_foreground))
            .child(div().min_w_0().truncate().child(entry.name.clone()))
            .when(entry.link, |name| name.child(hint("link", cx).flex_none()));
        cells(
            Checkbox::new(("pick", i)).checked(selected).on_click(cx.listener(move |this, on, _, cx| {
                if *on {
                    this.selected.insert(pick.clone());
                } else {
                    this.selected.remove(&pick);
                }
                cx.notify();
            })),
            div()
                .id(("name", i))
                .on_mouse_down(MouseButton::Left, cx.listener(move |this, e, _, cx| this.click(i, e, cx)))
                .child(name),
            (entry.kind == Kind::File).then(|| size(entry.size)).unwrap_or_default().into(),
            entry.modified.and_then(local_time).unwrap_or_default().into(),
        )
        .id(("file", i))
        .when(selected, |row| row.bg(cx.theme().list_active))
        .when(!selected, |row| row.hover(|s| s.bg(cx.theme().list_hover)))
        .context_menu(move |popup, _, cx| {
            let this = menu.read(cx);
            // For everything selected, when it was opened on one of those.
            let paths: Vec<_> = match this.selected.contains(&target.path) {
                true => this.selected.iter().cloned().collect(),
                false => vec![target.path.clone()],
            };
            let (open, download, rename, delete) = (menu.clone(), menu.clone(), menu.clone(), menu.clone());
            let (folder, from, entry) = (target.path.clone(), paths.clone(), target.clone());
            popup
                .when(target.kind == Kind::Folder, |popup| {
                    popup.item(PopupMenuItem::new("Open").on_click(move |_, _, cx| {
                        open.update(cx, |this, cx| this.go(folder.clone(), cx));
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

    fn render_jobs(&self, cx: &mut Context<Self>) -> Option<Div> {
        if self.jobs.is_empty() {
            return None;
        }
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
        let list = div().flex().flex_col().pr(px(20.)).children(jobs);
        Some(
            line()
                .items_start()
                .flex_none()
                .pt_2()
                .border_t_1()
                .border_color(cx.theme().border)
                .text_sm()
                .child(div().id("jobs").flex_1().min_w_0().max_h(px(150.)).child(list).overflow_y_scrollbar())
                .child(clear),
        )
    }
}

/// The columns, the same for the heading and every row.
fn cells(first: impl IntoElement, name: impl IntoElement, size: SharedString, modified: SharedString) -> Div {
    line()
        .h(px(28.))
        .w_full()
        .px_2()
        .gap_3()
        .child(div().w(px(20.)).flex_none().child(first))
        .child(div().flex_1().min_w_0().child(name))
        .child(div().w(px(90.)).flex_none().text_right().child(size))
        // Room for the scrollbar too.
        .child(div().w(px(165.)).flex_none().child(modified))
}

impl Render for FilesView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = column().id("files").track_focus(&self.focus).size_full().p_2().gap_2().child(self.render_top(cx));
        let count = self.listing.as_ref().map_or(0, |l| l.entries.len());
        let every = count > 0 && self.selected.len() == count;
        let heading = cells(
            Checkbox::new("every").checked(every).disabled(count == 0).on_click(cx.listener(|this, on, _, cx| {
                let all = this.listing.iter().flat_map(|l| &l.entries).map(|e| e.path.clone());
                this.selected = if *on { all.collect() } else { HashSet::new() };
                cx.notify();
            })),
            "Name",
            "Size".into(),
            "Modified".into(),
        )
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .border_b_1()
        .border_color(cx.theme().border);
        let this = cx.entity();
        let list = uniform_list("files", count, move |range, _, cx| {
            range.map(|i| this.update(cx, |this, cx| this.render_row(i, cx))).collect()
        })
        .track_scroll(&self.scroll)
        .size_full();
        let area = div().id("drop").relative().flex_1().min_h_0().flex().flex_col();
        let area = match (&self.problem, count) {
            (Some(why), _) => area.child(problem(why.clone(), cx).px_2()),
            (None, 0) => area.child(heading).child(hint(if self.waiting.is_some() { "Opening..." } else { "This folder is empty." }, cx).p_2()),
            _ => area
                .child(heading)
                .child(div().relative().flex_1().min_h_0().text_sm().child(list).vertical_scrollbar(&self.scroll)),
        };
        let color = cx.theme().primary;
        let area = area.when(self.asks.is_some() && self.listing.is_some(), |area| {
            area.drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(color.opacity(0.15)))
                .on_drop(cx.listener(|this, paths: &ExternalPaths, _, _| this.upload(paths.paths().to_vec())))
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
        let entry = |name: &str, kind| Entry { path: name.into(), name: name.into(), kind, link: false, size: 0, modified: None };
        let mut all = [entry("b", Kind::File), entry("A", Kind::File), entry("z", Kind::Folder), entry("C", Kind::Folder)];
        sort(&mut all);
        assert_eq!(all.map(|e| e.name), ["C", "z", "A", "b"]);
    }
}

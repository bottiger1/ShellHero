//! The main window: saved servers, tabs and the status line.

use std::{cell::Cell, collections::HashSet, rc::Rc, time::Duration};

use gpui_kit::{
    App, Context, Entity, FocusHandle, Focusable, KeyBinding, KeyDownEvent, MouseButton, NoAction, Render, SharedString,
    Subscription, Task, Window, actions,
    assets::IconName as Lucide,
    component::{
        ActiveTheme as _, Icon, IconName, Selectable as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariant, ButtonVariants as _},
        input::{Input, InputEvent, InputState},
        list::ListItem,
        menu::{PopupMenu, PopupMenuItem},
        tab::{Tab, TabBar},
        tree::{TreeEvent, TreeItem, TreeState, tree},
    },
    div, prelude::*, px, relative,
};
use sshtabs_core::store::{Server, clean_folder, new_id};

use crate::{
    dialogs::{self, line}, overview,
    shared::{Notice, Shared},
    tab::{self, Status, TabEvent, TabView},
    tunnels,
};

actions!(
    sshtabs,
    [QuickConnect, CloseTab, NextTab, PreviousTab, Bigger, Smaller, NormalSize, ToggleSidebar]
);

pub fn init(cx: &mut App) {
    let terminal = Some("Terminal");
    cx.bind_keys([
        // The component library uses these keys itself; in a terminal they go to the server.
        KeyBinding::new("tab", NoAction, terminal),
        KeyBinding::new("shift-tab", NoAction, terminal),
        KeyBinding::new("shift-f10", NoAction, terminal),
        KeyBinding::new("ctrl-shift-c", tab::Copy, terminal),
        KeyBinding::new("ctrl-shift-v", tab::Paste, terminal),
        KeyBinding::new("ctrl-shift-f", tab::Find, None),
        KeyBinding::new("escape", tab::FindClose, Some("FindBar")),
        KeyBinding::new("ctrl-tab", NextTab, None),
        KeyBinding::new("ctrl-shift-tab", PreviousTab, None),
        KeyBinding::new("ctrl-shift-t", QuickConnect, None),
        KeyBinding::new("ctrl-shift-w", CloseTab, None),
        KeyBinding::new("ctrl-=", Bigger, None),
        KeyBinding::new("ctrl-+", Bigger, None),
        KeyBinding::new("ctrl--", Smaller, None),
        KeyBinding::new("ctrl-0", NormalSize, None),
    ]);
}

struct OpenTab {
    /// Nothing for the list of tunnels.
    view: Option<Entity<TabView>>,
    _events: Option<Subscription>,
}

pub struct Workspace {
    tabs: Vec<OpenTab>,
    active: usize,
    show_tunnels: bool,
    /// The saved servers, over the left of the terminal. Always there without a tab.
    show_servers: bool,
    search: Entity<InputState>,
    tree: Entity<TreeState>,
    closed_folders: HashSet<SharedString>,
    focus: FocusHandle,
    /// Shown in the status line until the task ends.
    notice: Option<(SharedString, Task<()>)>,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for Workspace {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// What a row of the tree stands for.
#[derive(Clone, PartialEq)]
enum Row {
    Folder(String),
    Server(String),
}

impl Row {
    fn from_id(id: &str) -> Self {
        match id.split_at(2) {
            ("f:", path) => Row::Folder(path.into()),
            (_, id) => Row::Server(id.into()),
        }
    }
}

/// Builds the tree. With a search, only matching servers and their folders, all open.
fn tree_items(
    folders: &[String],
    servers: &[Server],
    search: &str,
    closed: &HashSet<SharedString>,
) -> Vec<TreeItem> {
    let search = search.trim().to_lowercase();
    let matches = |s: &Server| {
        search.is_empty()
            || [&s.name, &s.host, &s.folder, &s.username].iter().any(|t| t.to_lowercase().contains(&search))
    };
    fn level(
        parent: &str,
        folders: &[String],
        servers: &[&Server],
        searching: bool,
        closed: &HashSet<SharedString>,
    ) -> Vec<TreeItem> {
        let mut items = Vec::new();
        for path in folders {
            let (up, name) = path.rsplit_once('/').unwrap_or(("", path));
            if up != parent {
                continue;
            }
            let children = level(path, folders, servers, searching, closed);
            if searching && children.is_empty() {
                continue;
            }
            let id = SharedString::from(format!("f:{path}"));
            let open = searching || !closed.contains(&id);
            items.push(TreeItem::new(id, name.to_owned()).folder(true).expanded(open).children(children));
        }
        let mut here: Vec<_> = servers.iter().filter(|s| clean_folder(&s.folder) == parent).collect();
        here.sort_by_key(|s| label(s).to_lowercase());
        items.extend(here.iter().map(|s| TreeItem::new(format!("s:{}", s.id), label(s))));
        items
    }
    let servers: Vec<_> = servers.iter().filter(|s| matches(s)).collect();
    level("", folders, &servers, !search.is_empty(), closed)
}

pub fn label(s: &Server) -> String {
    if s.name.is_empty() { s.host.clone() } else { s.name.clone() }
}

fn save(cx: &mut App, f: impl FnOnce(&mut sshtabs_core::store::Store)) {
    if let Err(e) = Shared::change(cx, f) {
        crate::alert(&e, cx);
    }
}

impl Workspace {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
        let tree = cx.new(|cx| TreeState::new(cx));
        let subscriptions = vec![
            cx.subscribe(&search, |this, _, e: &InputEvent, cx| {
                if let InputEvent::Change = e {
                    this.fill_tree(cx);
                }
            }),
            cx.subscribe(&tree, |this, _, e: &TreeEvent, cx| {
                // While searching every folder is open, which says nothing about later.
                if this.search.read(cx).value().is_empty() {
                    match e {
                        TreeEvent::Expanded(id) => this.closed_folders.remove(id),
                        TreeEvent::Collapsed(id) => this.closed_folders.insert(id.clone()),
                    };
                }
            }),
            cx.observe_global::<Shared>(|this, cx| {
                this.fill_tree(cx);
                cx.notify();
            }),
            cx.observe_global::<Notice>(|this, cx| {
                let text = cx.global::<Notice>().0.clone();
                let end = cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(Duration::from_secs(4)).await;
                    let _ = this.update(cx, |this: &mut Self, cx| {
                        this.notice = None;
                        cx.notify();
                    });
                });
                this.notice = Some((text, end));
                cx.notify();
            }),
            // A dialog opened from a menu gives the keyboard back to the menu, which is gone.
            cx.on_focus_lost(window, |this, window, cx| {
                if !window.has_active_dialog(cx) {
                    this.select(this.active, window, cx);
                }
            }),
        ];
        let (this, asking) = (cx.weak_entity(), Rc::new(Cell::new(false)));
        window.on_window_should_close(cx, move |window, cx| {
            let open = this
                .read_with(cx, |this, cx| this.terminals().filter(|t| t.read(cx).is_open()).count())
                .unwrap_or(0);
            if open == 0 {
                return true;
            }
            let text = if open == 1 {
                "One tab is connected. Closing the window disconnects it.".to_string()
            } else {
                format!("{open} tabs are connected. Closing the window disconnects them.")
            };
            // Asks once, also when the close button is pressed again meanwhile.
            if !asking.replace(true) {
                let asking = asking.clone();
                window.open_alert_dialog(cx, move |alert, _, _| {
                    let asking = asking.clone();
                    alert
                        .confirm()
                        .title("Close SshTabs?")
                        .description(text.clone())
                        .ok_text("Close")
                        .ok_variant(ButtonVariant::Danger)
                        .on_close(move |_, _, _| asking.set(false))
                        .on_ok(|_, window, _| {
                            window.remove_window();
                            true
                        })
                });
            }
            false
        });
        let mut this = Self {
            tabs: Vec::new(),
            active: 0,
            show_tunnels: false,
            show_servers: true,
            search,
            tree,
            closed_folders: HashSet::new(),
            focus: cx.focus_handle(),
            notice: None,
            _subscriptions: subscriptions,
        };
        this.fill_tree(cx);
        this
    }

    fn fill_tree(&mut self, cx: &mut Context<Self>) {
        let store = &Shared::get(cx).store;
        let search = self.search.read(cx).value();
        let items = tree_items(&store.all_folders(), &store.servers, &search, &self.closed_folders);
        self.tree.update(cx, |tree, cx| tree.set_items(items, cx));
    }

    pub fn active(&self) -> Option<&Entity<TabView>> {
        self.tabs.get(self.active).and_then(|t| t.view.as_ref())
    }

    fn terminals(&self) -> impl Iterator<Item = &Entity<TabView>> {
        self.tabs.iter().filter_map(|t| t.view.as_ref())
    }

    /// Opens the list of all tunnels, or goes to it.
    fn show_overview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let index = self.tabs.iter().position(|t| t.view.is_none()).unwrap_or_else(|| {
            self.tabs.push(OpenTab { view: None, _events: None });
            self.tabs.len() - 1
        });
        self.show_servers = false;
        self.select(index, window, cx);
    }

    pub fn show(&mut self, view: &Entity<TabView>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(i) = self.tabs.iter().position(|t| t.view.as_ref() == Some(view)) {
            self.select(i, window, cx);
        }
    }

    pub fn open(&mut self, server: Server, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.new(|cx| TabView::new(server, window, cx));
        let events = cx.subscribe(&view, |_, _, _: &TabEvent, cx| cx.notify());
        self.tabs.push(OpenTab { view: Some(view), _events: Some(events) });
        self.show_servers = false;
        self.select(self.tabs.len() - 1, window, cx);
    }

    pub fn open_saved(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(server) = Shared::get(cx).store.server(id).cloned() {
            self.open(server, window, cx);
        }
    }

    fn select(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.active = index.min(self.tabs.len().saturating_sub(1));
        match self.active() {
            Some(view) => {
                window.set_window_title(&format!("{} - SshTabs", view.read(cx).title()));
                view.update(cx, |view, cx| view.take_focus(window, cx));
            }
            None => {
                window.set_window_title(if self.tabs.is_empty() { "SshTabs" } else { "Tunnels - SshTabs" });
                self.focus.focus(window, cx);
            }
        }
        cx.notify();
    }

    fn step(&mut self, by: isize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tabs.is_empty() {
            let next = (self.active as isize + by).rem_euclid(self.tabs.len() as isize);
            self.select(next as usize, window, cx);
        }
    }

    /// Closes a tab, asking first when it is connected.
    fn close(&mut self, view: &Entity<TabView>, window: &mut Window, cx: &mut Context<Self>) {
        if !view.read(cx).is_open() {
            return self.close_now(view, window, cx);
        }
        let (this, view) = (cx.entity(), view.clone());
        let name = view.read(cx).title();
        dialogs::confirm(
            format!("Close {name}?"),
            "This tab is connected. Closing it ends the session and its tunnels.",
            "Close",
            window,
            cx,
            move |window, cx| this.update(cx, |this, cx| this.close_now(&view, window, cx)),
        );
    }

    fn close_now(&mut self, view: &Entity<TabView>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(i) = self.tabs.iter().position(|t| t.view.as_ref() == Some(view)) {
            self.remove(i, window, cx);
        }
    }

    /// Closes the tab at this place, asking first when it is connected.
    fn close_at(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        match self.tabs.get(i).map(|t| t.view.clone()) {
            Some(Some(view)) => self.close(&view, window, cx),
            Some(None) => self.remove(i, window, cx),
            None => {}
        }
    }

    fn remove(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.tabs.remove(i);
        self.show_servers |= self.tabs.is_empty();
        let active = if i < self.active { self.active - 1 } else { self.active };
        self.select(active, window, cx);
    }

    fn move_tab(&mut self, from: usize, to: usize, window: &mut Window, cx: &mut Context<Self>) {
        if from < self.tabs.len() && to < self.tabs.len() {
            let tab = self.tabs.remove(from);
            self.tabs.insert(to, tab);
            self.select(to, window, cx);
        }
    }

    fn quick_connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity();
        dialogs::ask_text(
            "Quick connect",
            "Connect",
            "user@host:port",
            "",
            window,
            cx,
            move |text, window, cx| {
                let server = Shared::settings(cx).quick_server(text)?;
                window.close_dialog(cx);
                this.update(cx, |this, cx| this.open(server, window, cx));
                Ok(())
            },
        );
    }

    fn zoom(&mut self, by: f32, cx: &mut Context<Self>) {
        cx.update_global::<Shared, _>(|shared, _| {
            shared.zoom = if by == 0. { 0. } else { shared.font_size() + by - shared.store.settings.font_size };
        });
    }

    fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.show_servers {
            return self.hide_servers(window, cx);
        }
        self.show_servers = true;
        // Typing searches at once.
        self.search.update(cx, |search, cx| search.focus(window, cx));
        cx.notify();
    }

    fn hide_servers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Without a tab there is nothing under it.
        if self.show_servers && !self.tabs.is_empty() {
            self.show_servers = false;
            self.select(self.active, window, cx);
        }
    }

    // --- Drawing

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let this = cx.entity();
        let bar = TabBar::new("tabs")
            .selected_index(self.active)
            .max_width(px(220.))
            .menu(true)
            .suffix(
                div().px_1().child(
                    Button::new("quick")
                        .ghost()
                        .small()
                        .icon(IconName::Plus)
                        .tooltip("Quick connect (Ctrl+Shift+T)")
                        .on_click(cx.listener(|this, _, window, cx| this.quick_connect(window, cx))),
                ),
            )
            .on_click(cx.listener(|this, i: &usize, window, cx| this.select(*i, window, cx)))
            .on_reorder({
                let this = this.clone();
                move |from, to, window, cx| this.update(cx, |this, cx| this.move_tab(from, to, window, cx))
            })
            .context_menu(move |i, menu, _, cx| tab_menu(&this, i, menu, cx));
        bar.children(self.tabs.iter().enumerate().map(|(i, t)| {
            let theme = cx.theme();
            let (title, sign) = match &t.view {
                Some(view) => {
                    let view = view.read(cx);
                    let color = match &view.status {
                        Status::Connecting => theme.warning,
                        Status::Connected { .. } => theme.success,
                        Status::Closed(_) => theme.muted_foreground,
                    };
                    (view.title(), div().size_2().rounded_full().bg(color))
                }
                None => ("Tunnels".into(), div().child(Icon::new(Lucide::Cable).xsmall())),
            };
            let (this, that) = (cx.entity(), cx.entity());
            Tab::new()
                .label(title)
                .prefix(sign.ml_2())
                .suffix(
                    div().mr_1().child(
                        Button::new(("close-tab", i)).ghost().xsmall().icon(IconName::Close).tooltip("Close").on_click(
                            move |_, window, cx| {
                                cx.stop_propagation();
                                this.update(cx, |this, cx| this.close_at(i, window, cx));
                            },
                        ),
                    ),
                )
                .on_mouse_down(MouseButton::Middle, move |_, window, cx| {
                    that.update(cx, |this, cx| this.close_at(i, window, cx));
                })
        }))
    }

    fn render_bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let button = |id: &'static str, icon: Lucide, label: &'static str| {
            Button::new(id).ghost().small().icon(icon).label(label)
        };
        line()
            .flex_none()
            .gap_1()
            .h(px(34.))
            .px_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().sidebar)
            .text_color(cx.theme().sidebar_foreground)
            .child(
                button("sidebar", Lucide::Server, "Servers")
                    .selected(self.show_servers)
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_sidebar(window, cx))),
            )
            .child(button("add", Lucide::Plus, "New server").on_click(|_, window, cx| {
                dialogs::server::edit(Shared::settings(cx).new_server(), true, window, cx);
            }))
            .child(button("overview", Lucide::Cable, "Tunnels").on_click(
                cx.listener(|this, _, window, cx| this.show_overview(window, cx)),
            ))
            .child(button("keys", Lucide::KeyRound, "Keys").on_click(|_, window, cx| {
                dialogs::keys::open(window, cx);
            }))
            .child(button("settings", Lucide::Settings, "Settings").on_click(|_, window, cx| {
                dialogs::settings::open(window, cx);
            }))
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (this, menu, end) = (cx.entity(), cx.entity(), cx.entity());
        let empty = Shared::get(cx).store.servers.is_empty();
        let servers = tree(&self.tree, move |i, entry, _, _, cx| {
            let item = entry.item();
            let folder = item.is_folder();
            let icon = match (folder, entry.is_expanded()) {
                (true, true) => Lucide::FolderOpen,
                (true, false) => Lucide::Folder,
                _ => Lucide::Server,
            };
            let (this, id) = (this.clone(), item.id.clone());
            let zones = match Row::from_id(&item.id) {
                // Under an open folder come the things in it, not the next folder.
                Row::Folder(f) if entry.is_expanded() && !item.children.is_empty() => {
                    vec![drop_zone(&this, Place::Before(f.clone()), 0., 0.35), drop_zone(&this, Place::Into(f), 0.35, 0.65)]
                }
                Row::Folder(f) => vec![
                    drop_zone(&this, Place::Before(f.clone()), 0., 0.3),
                    drop_zone(&this, Place::Into(f.clone()), 0.3, 0.4),
                    drop_zone(&this, Place::After(f), 0.7, 0.3),
                ],
                Row::Server(id) => {
                    let folder = Shared::get(cx).store.server(&id).map(|s| clean_folder(&s.folder)).unwrap_or_default();
                    vec![drop_zone(&this, Place::Into(folder), 0., 1.)]
                }
            };
            ListItem::new(i).py_0().child(
                div()
                    .id(("row", i))
                    .relative()
                    .w_full()
                    .py_0p5()
                    .when(folder, |row| {
                        let Row::Folder(path) = Row::from_id(&item.id) else { return row };
                        row.on_drag(DraggedFolder(path), |dragged, _, _, cx| {
                            let dragged = dragged.clone();
                            cx.new(|_| dragged)
                        })
                    })
                    .children(zones)
                    .flex()
                    .items_center()
                    .gap_2()
                    .pl(px(14. * entry.depth() as f32))
                    .text_sm()
                    .child(Icon::new(icon).small().text_color(cx.theme().muted_foreground))
                    .child(div().truncate().child(item.label.clone()))
                    .on_mouse_down(MouseButton::Left, move |e, window, cx| {
                        if e.click_count == 2
                            && let Row::Server(id) = Row::from_id(&id)
                        {
                            // After this click is done, or the list takes the focus back.
                            let this = this.clone();
                            window.defer(cx, move |window, cx| {
                                this.update(cx, |this, cx| this.open_saved(&id, window, cx));
                            });
                        }
                    }),
            )
        })
        .context_menu(move |_, entry, m, window, cx| row_menu(&menu, Row::from_id(&entry.item().id), m, window, cx));
        div()
            .absolute()
            .top_0()
            .left_0()
            .h_full()
            .w(px(280.))
            .max_w_full()
            .occlude()
            .border_r_1()
            .border_color(cx.theme().border)
            .shadow_lg()
            .capture_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                if e.keystroke.key == "escape" && !this.tabs.is_empty() {
                    cx.stop_propagation();
                    this.hide_servers(window, cx);
                }
            }))
            .flex()
            .flex_col()
            .bg(cx.theme().sidebar)
            .text_color(cx.theme().sidebar_foreground)
            .child(div().p_2().child(Input::new(&self.search).small().prefix(IconName::Search).cleanable(true)))
            .child(
                div()
                    .id("servers")
                    .flex_1()
                    .min_h_0()
                    // Below the last row.
                    .on_drop(move |dragged: &DraggedFolder, _, cx| {
                        end.update(cx, |this, cx| this.drop_folder(&dragged.0, &Place::Into(String::new()), cx));
                    })
                    .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                        let row = this.tree.read(cx).selected_item().map(|i| Row::from_id(&i.id));
                        if e.keystroke.key == "enter" && let Some(Row::Server(id)) = row {
                            this.open_saved(&id, window, cx);
                        }
                    }))
                    .child(if empty {
                        div()
                            .p_3()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(dialogs::hint("No saved servers yet.", cx))
                            .child(Button::new("import-first").small().label("Import from putty-nd").on_click(
                                |_, window, cx| dialogs::import::open(window, cx),
                            ))
                            .into_any_element()
                    } else {
                        servers.into_any_element()
                    }),
            )
    }

    /// What was copied or pasted at the left, tunnels and encryption at the right.
    fn render_status(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let view = self.active().map(|view| view.read(cx));
        let theme = cx.theme();
        let left = match (&self.notice, view.map(|v| &v.status)) {
            (Some((text, _)), _) => line()
                .gap_1()
                .text_color(theme.foreground)
                .child(Icon::new(IconName::Check).xsmall().text_color(theme.success))
                .child(text.clone()),
            (None, Some(Status::Connecting)) => line().child("Connecting..."),
            (None, Some(Status::Closed(_))) => line().child("Not connected"),
            _ => line(),
        };
        let tunnels = view.map(|v| tunnels::summary(&v.tunnels).unwrap_or_else(|| "Tunnels".into()));
        let security = view.and_then(|v| match &v.status {
            Status::Connected { security } => Some((format!("{} ({})", v.title(), overview::address(&v.server)), security.clone())),
            _ => None,
        });
        line()
            .flex_none()
            .h(px(26.))
            .px_3()
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.background)
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(left.flex_1().min_w_0().truncate())
            .children(tunnels.map(|label| {
                Button::new("tunnels").ghost().xsmall().label(label).selected(self.show_tunnels).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.show_tunnels ^= true;
                        cx.notify();
                    },
                ))
            }))
            .children(security.map(|(server, security)| {
                let (icon, color, tip) = if security.post_quantum() {
                    (Lucide::ShieldCheck, theme.success, "Post-quantum encryption. Click for details")
                } else {
                    (Lucide::Lock, theme.muted_foreground, "Encrypted, not post-quantum. Click for details")
                };
                Button::new("security").ghost().xsmall().icon(Icon::new(icon).text_color(color)).tooltip(tip).on_click(
                    move |_, window, cx| dialogs::connection::open(server.clone(), security.clone(), window, cx),
                )
            }))
    }

    /// Moves a folder and keeps closed ones closed under their new path.
    fn place_folder(&mut self, folder: &str, parent: &str, before: Option<&str>, cx: &mut Context<Self>) {
        let mut result = Ok(String::new());
        save(cx, |store| result = store.place_folder(folder, parent, before));
        match result {
            Ok(to) => {
                let old = format!("f:{folder}");
                self.closed_folders = std::mem::take(&mut self.closed_folders)
                    .into_iter()
                    .map(|id| match id.strip_prefix(&old) {
                        Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("f:{to}{rest}").into(),
                        _ => id,
                    })
                    .collect();
            }
            Err(e) => crate::alert(&e, cx),
        }
    }

    fn drop_folder(&mut self, dragged: &str, place: &Place, cx: &mut Context<Self>) {
        let parent_of = |f: &str| f.rsplit_once('/').map_or(String::new(), |(up, _)| up.to_owned());
        match place {
            Place::Into(parent) => self.place_folder(dragged, parent, None, cx),
            Place::Before(f) => self.place_folder(dragged, &parent_of(f), Some(f), cx),
            Place::After(f) => {
                let beside = Shared::get(cx).store.beside(f);
                let next = beside.iter().skip_while(|b| *b != f).nth(1);
                self.place_folder(dragged, &parent_of(f), next.map(String::as_str), cx);
            }
        }
    }
}

/// Where a dragged folder can go.
#[derive(Clone)]
enum Place {
    Before(String),
    /// Into this folder, or to the top level when empty. Always at the end.
    Into(String),
    After(String),
}

/// A folder being dragged, and what it looks like under the mouse.
#[derive(Clone)]
struct DraggedFolder(String);

impl Render for DraggedFolder {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let name = self.0.rsplit('/').next().unwrap_or_default().to_owned();
        line()
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().popover)
            .text_color(cx.theme().popover_foreground)
            .text_sm()
            .child(Icon::new(Lucide::Folder).small())
            .child(name)
    }
}

/// A part of a row, from `top` down for `height` of it, that takes a dragged folder.
fn drop_zone(this: &Entity<Workspace>, place: Place, top: f32, height: f32) -> gpui_kit::Div {
    let (this, mark) = (this.clone(), place.clone());
    div()
        .absolute()
        .left_0()
        .right_0()
        .top(relative(top))
        .h(relative(height))
        .drag_over::<DraggedFolder>(move |style, _, _, cx| {
            let color = cx.theme().primary;
            match mark {
                Place::Before(_) => style.border_t_2().border_color(color),
                Place::Into(_) => style.bg(color.opacity(0.2)),
                Place::After(_) => style.border_b_2().border_color(color),
            }
        })
        .on_drop(move |dragged: &DraggedFolder, _, cx| {
            this.update(cx, |this, cx| this.drop_folder(&dragged.0, &place, cx));
        })
}

fn tab_menu(this: &Entity<Workspace>, i: usize, menu: PopupMenu, cx: &App) -> PopupMenu {
    let Some(view) = this.read(cx).tabs.get(i).map(|t| t.view.clone()) else { return menu };
    let Some(view) = view else {
        let this = this.clone();
        return menu.item(PopupMenuItem::new("Close").on_click(move |_, window, cx| {
            this.update(cx, |this, cx| this.close_at(i, window, cx));
        }));
    };
    let tab = view.read(cx);
    let saved = Shared::get(cx).store.server(&tab.server.id).is_some();
    let (open, server) = (tab.is_open(), tab.server.clone());
    let (rename, again, close, copy) = (view.clone(), view.clone(), view, this.clone());
    let this = this.clone();
    menu.item(PopupMenuItem::new("Reconnect").disabled(open).on_click(move |_, _, cx| {
        again.update(cx, |view, cx| view.connect(cx));
    }))
    .item(PopupMenuItem::new("Duplicate").on_click({
        let server = server.clone();
        move |_, window, cx| copy.update(cx, |this, cx| this.open(server.clone(), window, cx))
    }))
    .item(PopupMenuItem::new("Rename...").on_click(move |_, window, cx| {
        let (view, title) = (rename.clone(), rename.read(cx).title());
        dialogs::ask_text("Rename tab", "Rename", "Name", &title, window, cx, move |name, window, cx| {
            window.close_dialog(cx);
            view.update(cx, |view, cx| view.rename(name.trim(), cx));
            Ok(())
        });
    }))
    .item(
        PopupMenuItem::new(if saved { "Edit server..." } else { "Save server..." })
            .on_click(move |_, window, cx| {
                // The tab's copy is from when it connected. The saved one may have changed since.
                let now = Shared::get(cx).store.server(&server.id).cloned().unwrap_or_else(|| server.clone());
                dialogs::server::edit(now, !saved, window, cx);
            }),
    )
    .separator()
    .item(PopupMenuItem::new("Close").on_click(move |_, window, cx| {
        this.update(cx, |this, cx| this.close(&close, window, cx));
    }))
}

fn row_menu(
    this: &Entity<Workspace>,
    row: Row,
    menu: PopupMenu,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    match row {
        Row::Server(id) => {
            let Some(server) = Shared::get(cx).store.server(&id).cloned() else { return menu };
            let folders = Shared::get(cx).store.all_folders();
            let (this, open) = (this.clone(), id.clone());
            let (edit, copy, name) = (server.clone(), server.clone(), label(&server));
            menu.item(PopupMenuItem::new("Open").on_click(move |_, window, cx| {
                this.update(cx, |this, cx| this.open_saved(&open, window, cx));
            }))
            .separator()
            .item(PopupMenuItem::new("Edit...").on_click(move |_, window, cx| {
                dialogs::server::edit(edit.clone(), false, window, cx);
            }))
            .item(PopupMenuItem::new("Duplicate...").on_click(move |_, window, cx| {
                let copy = Server { id: new_id(), name: format!("{} copy", label(&copy)), ..copy.clone() };
                dialogs::server::edit(copy, true, window, cx);
            }))
            .submenu("Move to", window, cx, {
                let id = id.clone();
                move |menu, _, _| {
                    let top = [String::new()];
                    top.iter().chain(&folders).fold(menu, |menu, folder| {
                        let (id, to) = (id.clone(), folder.clone());
                        let name = if folder.is_empty() { "(top level)" } else { folder };
                        menu.item(
                            PopupMenuItem::new(name.to_owned())
                                .checked(clean_folder(&server.folder) == *folder)
                                .on_click(move |_, _, cx| {
                                    save(cx, |store| {
                                        if let Some(s) = store.servers.iter_mut().find(|s| s.id == id) {
                                            s.folder = to.clone();
                                        }
                                    });
                                }),
                        )
                    })
                }
            })
            .separator()
            .item(PopupMenuItem::new("Delete...").danger().on_click(move |_, window, cx| {
                let id = id.clone();
                dialogs::confirm(
                    format!("Delete {name}?"),
                    "This removes the saved server with its password and tunnels. Open tabs stay open.",
                    "Delete",
                    window,
                    cx,
                    move |_, cx| save(cx, |store| store.servers.retain(|s| s.id != id)),
                );
            }))
        }
        Row::Folder(path) => {
            let store = &Shared::get(cx).store;
            let (beside, arranged) = (store.beside(&path), store.folders_arranged);
            let at = beside.iter().position(|f| *f == path).unwrap_or(0);
            let shift = |title: &'static str, possible: bool, before: Option<String>| {
                let (this, path) = (this.clone(), path.clone());
                PopupMenuItem::new(title).disabled(!possible).on_click(move |_, _, cx| {
                    let parent = path.rsplit_once('/').map_or("", |(up, _)| up);
                    this.update(cx, |this, cx| this.place_folder(&path, parent, before.as_deref(), cx));
                })
            };
            let up = shift("Move up", at > 0, at.checked_sub(1).map(|i| beside[i].clone()));
            let down = shift("Move down", at + 1 < beside.len(), beside.get(at + 2).cloned());
            let (inside, new, rename, delete) = (path.clone(), path.clone(), path.clone(), path);
            menu.item(PopupMenuItem::new("New server here...").on_click(move |_, window, cx| {
                let server = Server { folder: inside.clone(), ..Shared::settings(cx).new_server() };
                dialogs::server::edit(server, true, window, cx);
            }))
            .item(PopupMenuItem::new("New folder here...").on_click(move |_, window, cx| {
                new_folder(&new, window, cx);
            }))
            .item(PopupMenuItem::new("Rename or move...").on_click(move |_, window, cx| {
                let from = rename.clone();
                dialogs::ask_text("Rename folder", "Rename", "Folder/Subfolder", &rename, window, cx, move |to, window, cx| {
                    if clean_folder(to).is_empty() {
                        return Err("Type a name.".into());
                    }
                    window.close_dialog(cx);
                    save(cx, |store| store.rename_folder(&from, to));
                    Ok(())
                });
            }))
            .separator()
            .item(up)
            .item(down)
            .when(arranged, |menu| {
                menu.item(PopupMenuItem::new("Sort all folders by name").on_click(|_, _, cx| {
                    save(cx, |store| store.folders_arranged = false);
                }))
            })
            .separator()
            .item(PopupMenuItem::new("Delete...").danger().on_click(move |_, window, cx| {
                let path = delete.clone();
                let text = match Shared::get(cx).store.servers_in(&path) {
                    0 => "The folder has no servers in it.".to_string(),
                    1 => "This also deletes the server in it.".to_string(),
                    n => format!("This also deletes the {n} servers in it."),
                };
                dialogs::confirm(format!("Delete {path}?"), text, "Delete", window, cx, move |_, cx| {
                    save(cx, |store| store.delete_folder(&path));
                });
            }))
        }
    }
}

fn new_folder(parent: &str, window: &mut Window, cx: &mut App) {
    let parent = parent.to_owned();
    dialogs::ask_text("New folder", "Create", "Name", "", window, cx, move |name, window, cx| {
        let name = clean_folder(name);
        if name.is_empty() {
            return Err("Type a name.".into());
        }
        window.close_dialog(cx);
        let path = clean_folder(&format!("{parent}/{name}"));
        save(cx, |store| {
            if !store.all_folders().contains(&path) {
                store.folders.push(path);
            }
        });
        Ok(())
    });
}

impl Render for Workspace {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match self.active() {
            Some(view) => div().flex_1().min_h_0().child(view.clone()),
            None if !self.tabs.is_empty() => {
                let tabs = self.terminals().cloned().collect();
                div().flex_1().min_h_0().child(overview::page(&cx.entity(), tabs, cx))
            }
            // Beside the servers, which are always shown now.
            None => div().pl(px(280.)).flex_1().flex().flex_col().items_center().justify_center().gap_2().child(dialogs::hint(
                "Double-click a server to connect, or press Ctrl+Shift+T for a quick connection.",
                cx,
            )),
        };
        let panel = self.active().filter(|_| self.show_tunnels).map(|view| tunnels::panel(view, cx));
        let main = div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.render_bar(cx))
            .child(self.render_tabs(cx))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(content)
                    .children(panel)
                    .when(self.show_servers, |area| {
                        // A click beside the servers closes them and still reaches what is there.
                        area.child(div().absolute().size_full().on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| this.hide_servers(window, cx)),
                        ))
                        .child(self.render_sidebar(cx))
                    }),
            )
            .child(self.render_status(cx));
        div()
            .size_full()
            .key_context("Workspace")
            .track_focus(&self.focus)
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_action(cx.listener(|this, _: &QuickConnect, window, cx| this.quick_connect(window, cx)))
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
                this.close_at(this.active, window, cx);
            }))
            .on_action(cx.listener(|this, _: &NextTab, window, cx| this.step(1, window, cx)))
            .on_action(cx.listener(|this, _: &PreviousTab, window, cx| this.step(-1, window, cx)))
            .on_action(cx.listener(|this, _: &Bigger, _, cx| this.zoom(1., cx)))
            .on_action(cx.listener(|this, _: &Smaller, _, cx| this.zoom(-1., cx)))
            .on_action(cx.listener(|this, _: &NormalSize, _, cx| this.zoom(0., cx)))
            .on_action(cx.listener(|this, _: &ToggleSidebar, window, cx| this.toggle_sidebar(window, cx)))
            .child(main)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(name: &str, folder: &str) -> Server {
        Server { id: name.into(), name: name.into(), folder: folder.into(), host: "h".into(), ..Default::default() }
    }

    fn show(items: &[TreeItem]) -> String {
        items
            .iter()
            .map(|i| if i.is_folder() { format!("{}[{}]", i.label, show(&i.children)) } else { i.label.to_string() })
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn tree() {
        let folders = ["A".to_string(), "A/B".into(), "Empty".into()];
        let servers = [server("two", "A/B"), server("One", "A"), server("top", "")];
        let closed = HashSet::from(["f:A".into()]);
        let all = tree_items(&folders, &servers, "", &closed);
        assert_eq!(show(&all), "A[B[two] One] Empty[] top");
        assert!(!all[0].is_expanded());
        let found = tree_items(&folders, &servers, "TWO", &closed);
        assert_eq!(show(&found), "A[B[two]]");
        assert!(found[0].is_expanded());
    }
}

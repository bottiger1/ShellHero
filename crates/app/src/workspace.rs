//! The main window: saved servers, tabs and the status line.

use std::{cell::Cell, collections::HashSet, rc::Rc, time::Duration};

use gpui_kit::{
    AnyWindowHandle, App, Bounds, Context, DisplayId, Entity, EntityId, FocusHandle, Focusable, Global, Hsla,
    KeyDownEvent, MouseButton, Pixels, Point, Render, ScrollHandle, SharedString, Size, Subscription, Task, WeakEntity, Window,
    WindowBounds, WindowOptions, actions,
    assets::IconName as Lucide,
    component::{
        ActiveTheme as _, Icon, IconName, Selectable as _, Sizable as _, TitleBar, WindowExt as _,
        button::{Button, ButtonVariant, ButtonVariants as _},
        input::{Input, InputEvent, InputState},
        list::ListItem,
        menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
        tab::{Tab, TabBar},
        tree::{TreeEvent, TreeItem, TreeState, tree},
    },
    WindowControlArea, deferred, div, point, prelude::*, px, relative, size,
};
use shellhero_core::{APP_NAME, store::{SavedTab, Server, TabKind, clean_folder, new_id}};

use crate::{
    dialogs::{self, line, master::Unlock}, host_keys::HostKeys, icons::{Art, ArtButton as _}, key_list::{self, KeyList}, look, overview, platform,
    shared::{self, Notice, Shared},
    tab::{Status, TabEvent, TabView},
    tunnels,
};

actions!(
    shellhero,
    [CloseTab, NextTab, PreviousTab, Bigger, Smaller, NormalSize]
);

/// What a tab shows.
#[derive(Clone, PartialEq)]
enum Page {
    Servers,
    /// The list of all tunnels.
    Tunnels,
    Keys(Entity<KeyList>),
    HostKeys(Entity<HostKeys>),
    /// A server's terminal or files.
    Terminal(Entity<TabView>),
}

impl Page {
    /// Only servers can have more than one tab in a window.
    fn same_kind(&self, other: &Page) -> bool {
        !matches!(self, Page::Terminal(_)) && std::mem::discriminant(self) == std::mem::discriminant(other)
    }
}

struct OpenTab {
    page: Page,
    /// It stays where it is, and only closes with its window.
    locked: bool,
    _events: Option<Subscription>,
}

impl OpenTab {
    fn new(page: Page) -> Self {
        Self { page, locked: false, _events: None }
    }

    fn view(&self) -> Option<&Entity<TabView>> {
        match &self.page {
            Page::Terminal(view) => Some(view),
            _ => None,
        }
    }
}

pub struct Workspace {
    tabs: Vec<OpenTab>,
    active: usize,
    /// Only counts while something is dragged.
    dragging: Option<Dragging>,
    /// A tab of another window that is over this one. Only counts while something is dragged.
    incoming: Option<Incoming>,
    /// Where the tabs are.
    strip: ScrollHandle,
    /// Where `strip` has the preview of the incoming tab, if it has one.
    preview_at: Cell<Option<usize>>,
    /// This window was made for a tab, so it closes with its last one.
    for_tab: bool,
    show_tunnels: bool,
    search: Entity<InputState>,
    tree: Entity<TreeState>,
    closed_folders: HashSet<SharedString>,
    /// The tabs of the last time are opened after the master password.
    restoring: bool,
    _remember: Task<()>,
    focus: FocusHandle,
    /// Shown in the status line until the task ends.
    notice: Option<(SharedString, Task<()>)>,
    /// Shown instead of everything else until the master password is typed.
    unlock: Option<Entity<Unlock>>,
    _subscriptions: Vec<Subscription>,
}

/// A tab on its way to another place.
#[derive(Clone, Copy)]
struct Dragging {
    from: usize,
    /// Where it is shown among the tabs.
    to: usize,
    /// Away from the tabs, so it goes to a window of its own.
    out: bool,
    /// Where in the tab the mouse took it.
    grip: Point<Pixels>,
}

/// A tab of another window that would come to this one when dropped now.
#[derive(Clone, PartialEq)]
struct Incoming {
    title: SharedString,
    sign: Sign,
    /// The corner of what is drawn under the mouse.
    corner: Point<Pixels>,
    /// Where it would go among the tabs.
    to: usize,
    /// There is such a tab already, which is shown instead.
    known: bool,
}

/// How far below or above the tabs still counts as being on them.
const PULL: Pixels = px(28.);

/// Every open window of the program.
#[derive(Default)]
struct Windows(Vec<(AnyWindowHandle, WeakEntity<Workspace>)>);

impl Global for Windows {}

/// The other windows. The one asking may be in the middle of something, so it is left out.
fn others(this: EntityId, cx: &App) -> Vec<(AnyWindowHandle, Entity<Workspace>)> {
    let all = cx.try_global::<Windows>().map(|w| w.0.as_slice()).unwrap_or_default();
    all.iter().filter(|w| w.1.entity_id() != this).filter_map(|(h, w)| Some((*h, w.upgrade()?))).collect()
}

pub const WINDOW: Size<Pixels> = size(px(1100.), px(700.));

/// Opens a window with the servers in it, and lets `then` add to it.
/// Takes the place of the one Windows draws.
fn title_bar(content: impl IntoElement, window: &Window, cx: &App) -> TitleBar {
    let theme = cx.theme();
    let button = |id: &'static str, icon: IconName, area: WindowControlArea| {
        let close = matches!(area, WindowControlArea::Close);
        let (over, text) = if close { (theme.danger, theme.danger_foreground) } else { (theme.secondary_hover, theme.secondary_foreground) };
        // Windows itself does what they are for.
        div()
            .id(id)
            .occlude()
            .window_control_area(area)
            .size(px(34.))
            .flex()
            .items_center()
            .justify_center()
            .hover(move |s| s.bg(over).text_color(text))
            .child(Icon::new(icon).small())
    };
    let size = if window.is_maximized() { IconName::WindowRestore } else { IconName::WindowMaximize };
    let buttons = div()
        .flex()
        .text_color(theme.sidebar_foreground)
        .child(button("minimize", IconName::WindowMinimize, WindowControlArea::Min))
        .child(button("maximize", size, WindowControlArea::Max))
        .child(button("close-window", IconName::WindowClose, WindowControlArea::Close));
    // The buttons need the room in a narrow window.
    let name = (window.viewport_size().width >= px(770.)).then(|| {
        let name = div().min_w_0().truncate().text_sm().font_weight(gpui_kit::FontWeight::SEMIBOLD).child(APP_NAME);
        line().min_w_0().pl_2().pr_3().child(Art::App.draw()).child(name)
    });
    TitleBar::new()
        .window_controls(false)
        .pl_1()
        .border_color(theme.border)
        .bg(theme.sidebar)
        .text_color(theme.sidebar_foreground)
        .child(line().gap_0().flex_1().min_w_0().children(name).child(content))
        // Above dialogs, which cover the rest of the window.
        .child(div().w(px(102.)).h(px(34.)).flex_none().child(deferred(buttons).with_priority(1000)))
}

pub fn open_window(
    bounds: Bounds<Pixels>,
    display_id: Option<DisplayId>,
    cx: &mut App,
    then: impl FnOnce(&Entity<Workspace>, &mut Window, &mut App) + 'static,
) {
    let options = WindowOptions {
        titlebar: Some(TitleBar::title_bar_options()),
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        display_id,
        window_min_size: Some(size(px(620.), px(320.))),
        // The app has its own limits. GPUI's would keep the terminal at 30 frames per second.
        inactive_frame_interval: None,
        low_power_frame_interval: None,
        thermal_frame_interval: None,
        ..Default::default()
    };
    gpui_kit::open_window(options, cx, |window, cx| {
        window.set_window_title(APP_NAME);
        look::follow(window, cx);
        let workspace = cx.new(|cx| Workspace::new(window, cx));
        then(&workspace, window, cx);
        workspace
    })
    .detach();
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

fn save(cx: &mut App, f: impl FnOnce(&mut shellhero_core::store::Store)) {
    if let Err(e) = Shared::change(cx, f) {
        crate::alert(&e, cx);
    }
}

/// Saves the tabs of all windows.
fn remember_tabs(cx: &mut App) {
    let windows = cx.try_global::<Windows>().map(|w| w.0.as_slice()).unwrap_or_default();
    let windows: Vec<_> = windows.iter().filter_map(|w| w.1.upgrade()).collect();
    // Otherwise the last window is closing, which saves them itself.
    if !windows.is_empty() && !windows.iter().any(|w| w.read(cx).restoring) {
        save_tabs(windows.iter().enumerate().flat_map(|(i, w)| w.read(cx).saved_tabs(i == 0, cx)).collect(), cx);
    }
}

fn save_tabs(tabs: Vec<SavedTab>, cx: &mut App) {
    let settings = Shared::settings(cx);
    let tabs = if settings.restore_tabs { tabs } else { Vec::new() };
    if settings.open_tabs != tabs {
        // Not worth a message. It is only a convenience.
        let _ = Shared::change(cx, |store| store.settings.open_tabs = tabs);
    }
}

impl Workspace {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
        let this = cx.weak_entity();
        let unlock = Shared::get(cx).store.is_locked().then(|| {
            cx.new(|cx| {
                Unlock::new(window, cx, move |window, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.unlock = None;
                        if this.restoring {
                            this.restore(window, cx);
                        }
                        this.select(this.active, window, cx);
                    });
                })
            })
        });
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
                    this.save_closed(cx);
                }
            }),
            cx.observe_global::<Shared>(|this, cx| {
                this.fill_tree(cx);
                this.remember(cx);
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
        let id = cx.entity_id();
        cx.on_release(move |this, cx| {
            // The tabs of the last window are those to open next time.
            if others(id, cx).is_empty() {
                if !this.restoring {
                    save_tabs(this.saved_tabs(true, cx), cx);
                }
            } else {
                remember_tabs(cx);
            }
            for view in this.terminals() {
                view.update(cx, |view, cx| view.end(cx));
            }
        })
        .detach();
        let here = (window.window_handle(), cx.weak_entity());
        let windows = &mut cx.default_global::<Windows>().0;
        windows.retain(|w| w.1.upgrade().is_some());
        windows.push(here);
        let (this, asking) = (cx.weak_entity(), Rc::new(Cell::new(false)));
        window.on_window_should_close(cx, move |window, cx| {
            let (open, warning) = this
                .read_with(cx, |this, cx| {
                    let shells = this.terminals().filter(|t| t.read(cx).files.is_none() && t.read(cx).is_open()).count();
                    let files = this.terminals().filter(|t| t.read(cx).files.is_some()).find_map(|t| t.read(cx).warning(cx));
                    (shells, files)
                })
                .unwrap_or_default();
            let text = match (warning, open) {
                (None, 0) => return true,
                (Some(warning), _) => warning,
                (None, 1) => "One tab is connected. Closing the window disconnects it.".into(),
                (None, _) => format!("{open} tabs are connected. Closing the window disconnects them."),
            };
            // Asks once, also when the close button is pressed again meanwhile.
            if !asking.replace(true) {
                let asking = asking.clone();
                window.open_alert_dialog(cx, move |alert, _, _| {
                    let asking = asking.clone();
                    alert
                        .confirm()
                        .title("Close this window?")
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
            tabs: vec![OpenTab::new(Page::Servers)],
            active: 0,
            dragging: None,
            incoming: None,
            strip: ScrollHandle::new(),
            preview_at: Cell::new(None),
            for_tab: false,
            show_tunnels: false,
            search,
            tree,
            closed_folders: Shared::settings(cx).collapsed.iter().map(|f| format!("f:{f}").into()).collect(),
            restoring: false,
            _remember: Task::ready(()),
            focus: cx.focus_handle(),
            notice: None,
            unlock,
            _subscriptions: subscriptions,
        };
        this.fill_tree(cx);
        this.select(0, window, cx);
        this
    }

    fn save_closed(&self, cx: &mut Context<Self>) {
        let mut collapsed: Vec<_> = self.closed_folders.iter().filter_map(|id| Some(id.strip_prefix("f:")?.to_owned())).collect();
        collapsed.sort();
        save(cx, |store| store.settings.collapsed = collapsed);
    }

    /// Opens the tabs of the last time, if that is wanted.
    pub fn restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.restoring = self.unlock.is_some();
        let settings = Shared::settings(cx);
        if self.restoring || !settings.restore_tabs {
            return;
        }
        let tabs = settings.open_tabs.clone();
        self.tabs.clear();
        let mut active = 0;
        for tab in tabs {
            match tab.kind {
                TabKind::Terminal | TabKind::Files => {
                    let Some(server) = Shared::get(cx).store.server(&tab.server).cloned() else { continue };
                    let view = cx.new(|cx| TabView::new(server, tab.kind == TabKind::Files, window, cx));
                    view.update(cx, |view, cx| {
                        view.name = tab.name;
                        if let Some(files) = &view.files {
                            files.update(cx, |files, _| files.first = tab.folder);
                        }
                    });
                    self.add(view, window, cx);
                }
                TabKind::Servers => self.open_page(Page::Servers, window, cx),
                TabKind::Tunnels => self.open_page(Page::Tunnels, window, cx),
                TabKind::Keys => self.open_keys(window, cx),
                TabKind::HostKeys => self.open_host_keys(window, cx),
            }
            if let Some(open) = self.tabs.get_mut(self.active) {
                open.locked |= tab.locked;
            }
            if tab.active {
                active = self.active;
            }
        }
        // There were none, or their servers are gone.
        if self.tabs.is_empty() {
            self.tabs.push(OpenTab::new(Page::Servers));
        }
        self.select(active, window, cx);
    }

    /// The tabs to open next time. Addresses that are not saved are left out.
    fn saved_tabs(&self, main: bool, cx: &App) -> Vec<SavedTab> {
        let saved = |(i, tab): (usize, &OpenTab)| {
            let active = main && i == self.active;
            let locked = tab.locked;
            let kind = match &tab.page {
                Page::Terminal(view) => {
                    let view = view.read(cx);
                    Shared::get(cx).store.server(&view.server.id)?;
                    return Some(SavedTab {
                        kind: if view.files.is_some() { TabKind::Files } else { TabKind::Terminal },
                        server: view.server.id.clone(),
                        name: view.name.clone(),
                        folder: view.files.as_ref().and_then(|f| f.read(cx).here()),
                        active,
                        locked,
                    });
                }
                Page::Servers => TabKind::Servers,
                Page::Tunnels => TabKind::Tunnels,
                Page::Keys(_) => TabKind::Keys,
                Page::HostKeys(_) => TabKind::HostKeys,
            };
            Some(SavedTab { kind, active, locked, ..Default::default() })
        };
        self.tabs.iter().enumerate().filter_map(saved).collect()
    }

    /// Saves the open tabs in a moment.
    fn remember(&mut self, cx: &mut Context<Self>) {
        self._remember = cx.spawn(async move |_, cx| {
            cx.background_executor().timer(Duration::from_millis(500)).await;
            cx.update(remember_tabs);
        });
    }

    fn fill_tree(&mut self, cx: &mut Context<Self>) {
        let store = &Shared::get(cx).store;
        let search = self.search.read(cx).value();
        let items = tree_items(&store.all_folders(), &store.servers, &search, &self.closed_folders);
        self.tree.update(cx, |tree, cx| tree.set_items(items, cx));
    }

    pub fn active(&self) -> Option<&Entity<TabView>> {
        self.tabs.get(self.active).and_then(OpenTab::view)
    }

    fn terminals(&self) -> impl Iterator<Item = &Entity<TabView>> {
        self.tabs.iter().filter_map(OpenTab::view)
    }

    /// Shows the tab of this kind, opening it when there is none.
    fn open_page(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        let index = self.tabs.iter().position(|t| t.page.same_kind(&page)).unwrap_or_else(|| {
            self.tabs.push(OpenTab::new(page));
            self.tabs.len() - 1
        });
        self.select(index, window, cx);
    }

    fn open_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_page(Page::Keys(key_list::page(cx)), window, cx);
    }

    fn open_host_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_page(Page::HostKeys(cx.new(|cx| HostKeys::new(window, cx))), window, cx);
    }

    pub fn show(&mut self, view: &Entity<TabView>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(i) = self.tabs.iter().position(|t| t.view() == Some(view)) {
            return self.select(i, window, cx);
        }
        for (handle, other) in others(cx.entity_id(), cx) {
            if other.read(cx).terminals().any(|t| t == view) {
                let _ = handle.update(cx, |_, window, cx| {
                    window.activate_window();
                    other.update(cx, |other, cx| other.show(view, window, cx));
                });
            }
        }
    }

    /// Opens a tab with a terminal, or with the server's files.
    pub fn open(&mut self, server: Server, files: bool, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.new(|cx| TabView::new(server, files, window, cx));
        self.add(view, window, cx);
    }

    fn add(&mut self, view: Entity<TabView>, window: &mut Window, cx: &mut Context<Self>) {
        let events = cx.subscribe(&view, |this, view, e: &TabEvent, cx| match e {
            TabEvent::Changed => {
                cx.notify();
                Self::tell_others(cx);
            }
            // Hidden tabs do not show it.
            TabEvent::Measured if this.active() == Some(&view) => cx.notify(),
            TabEvent::Measured => {}
        });
        self.tabs.push(OpenTab { page: Page::Terminal(view), locked: false, _events: Some(events) });
        self.select(self.tabs.len() - 1, window, cx);
        Self::tell_others(cx);
    }

    /// The list of tunnels in another window shows this one's tabs too.
    fn tell_others(cx: &mut Context<Self>) {
        let this = cx.entity_id();
        cx.defer(move |cx| {
            for (_, other) in others(this, cx) {
                other.update(cx, |_, cx| cx.notify());
            }
        });
    }

    pub fn open_saved(&mut self, id: &str, files: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(server) = Shared::get(cx).store.server(id).cloned() {
            self.open(server, files, window, cx);
        }
    }

    /// Connects to an address without saving it.
    fn quick_connect(window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity();
        dialogs::ask_text("Quick connect", "Connect", "user@host:port", "", window, cx, move |text, window, cx| {
            let server = Shared::settings(cx).quick_server(text)?;
            window.close_dialog(cx);
            this.update(cx, |this, cx| this.open(server, false, window, cx));
            Ok(())
        });
    }

    fn select(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.active = index.min(self.tabs.len().saturating_sub(1));
        self.remember(cx);
        match self.tabs.get(self.active).map(|t| &t.page) {
            Some(Page::Terminal(view)) => {
                window.set_window_title(&format!("{} - {APP_NAME}", view.read(cx).title()));
                view.update(cx, |view, cx| view.take_focus(window, cx));
            }
            Some(Page::Servers) => {
                window.set_window_title(&format!("Servers - {APP_NAME}"));
                // Typing searches at once.
                self.search.update(cx, |search, cx| search.focus(window, cx));
            }
            Some(Page::HostKeys(list)) => {
                window.set_window_title(&format!("Host keys - {APP_NAME}"));
                list.update(cx, |list, cx| {
                    list.reload(cx);
                    list.take_focus(window, cx);
                });
            }
            other => {
                window.set_window_title(&match other {
                    Some(Page::Keys(_)) => format!("Keys - {APP_NAME}"),
                    Some(_) => format!("Tunnels - {APP_NAME}"),
                    None => APP_NAME.into(),
                });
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

    /// Closes a tab, asking first when that ends something.
    fn close(&mut self, view: &Entity<TabView>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(warning) = view.read(cx).warning(cx) else { return self.close_now(view, window, cx) };
        let (this, view) = (cx.entity(), view.clone());
        let name = view.read(cx).title();
        dialogs::confirm(format!("Close {name}?"), warning, "Close", window, cx, move |window, cx| {
            this.update(cx, |this, cx| this.close_now(&view, window, cx));
        });
    }

    fn close_now(&mut self, view: &Entity<TabView>, window: &mut Window, cx: &mut Context<Self>) {
        self.take_out(&Page::Terminal(view.clone()), window, cx);
        view.update(cx, |view, cx| view.end(cx));
    }

    /// Removes a tab without ending it.
    fn take_out(&mut self, page: &Page, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(i) = self.tabs.iter().position(|t| t.page == *page) {
            self.remove(i, window, cx);
        }
    }

    /// Closes the tab at this place, asking first when it is connected.
    fn close_at(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        match self.tabs.get(i) {
            Some(tab) if tab.locked => shared::notice("This tab is locked.".into(), cx),
            Some(OpenTab { page: Page::Terminal(view), .. }) => self.close(&view.clone(), window, cx),
            Some(_) => self.remove(i, window, cx),
            None => {}
        }
    }

    fn lock(&mut self, page: &Page, locked: bool, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.page == *page) {
            tab.locked = locked;
            self.remember(cx);
            cx.notify();
        }
    }

    fn remove(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.tabs.remove(i);
        let active = if i < self.active { self.active - 1 } else { self.active };
        self.select(active, window, cx);
        Self::tell_others(cx);
        // The last window stays, or the whole program would end with a tab.
        if self.for_tab && self.tabs.is_empty() && !others(cx.entity_id(), cx).is_empty() {
            window.remove_window();
        }
    }

    /// While a tab is dragged over another one, the others make room for it.
    fn drag_tab_over(&mut self, shown_at: usize, right_half: bool, cx: &mut Context<Self>) {
        if let Some(d) = &mut self.dragging
            && let Some(to) = drag_target(d.to, shown_at, right_half)
        {
            d.to = to;
            cx.notify();
        }
    }

    /// Whether a dragged tab is away from the others.
    fn drag_tab_out(&mut self, out: bool, cx: &mut Context<Self>) {
        if let Some(d) = &mut self.dragging
            && d.out != out
        {
            d.out = out;
            if out {
                d.to = d.from;
            }
            cx.notify();
        }
    }

    /// Leaves the dragged tab where it is shown, or moves it to the window under the mouse.
    fn drop_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Dragging { from, to, out, .. }) = self.dragging.take() else { return };
        if from.max(to) >= self.tabs.len() {
            return Self::end_preview(cx);
        }
        if out {
            let at = window.bounds().origin + window.mouse_position();
            self.move_out(from, Some(at), window, cx);
            // After the move, which goes to where the preview is.
            return Self::end_preview(cx);
        }
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        self.select(to, window, cx);
    }

    /// Shows the dragged tab in the window under the mouse, if it would go there.
    fn preview_out(&self, window: &Window, cx: &mut Context<Self>) {
        let Some(d) = self.dragging.filter(|d| d.out && d.from < self.tabs.len()) else { return Self::end_preview(cx) };
        let page = self.tabs[d.from].page.clone();
        let (title, sign) = self.face(&page, cx);
        let at = window.bounds().origin + window.mouse_position();
        let (this, here) = (cx.entity_id(), window.window_handle());
        // This window is in use until then, and may be the one under the mouse.
        cx.defer(move |cx| {
            let target = window_at(at, this, here, cx).map(|(_, target)| target);
            for (handle, other) in others(this, cx) {
                let _ = handle.update(cx, |_, window, cx| {
                    let mouse = (target.as_ref() == Some(&other)).then(|| at - window.bounds().origin);
                    other.update(cx, |other, cx| {
                        let incoming = mouse.map(|mouse| {
                            let known = other.tabs.iter().position(|t| t.page.same_kind(&page));
                            let to = known.unwrap_or_else(|| other.place_at(mouse));
                            Incoming { title: title.clone(), sign, corner: mouse - d.grip, to, known: known.is_some() }
                        });
                        other.set_incoming(incoming, cx);
                    });
                });
            }
        });
    }

    fn end_preview(cx: &mut Context<Self>) {
        let this = cx.entity_id();
        cx.defer(move |cx| {
            for (_, other) in others(this, cx) {
                other.update(cx, |other, cx| other.set_incoming(None, cx));
            }
        });
    }

    fn set_incoming(&mut self, incoming: Option<Incoming>, cx: &mut Context<Self>) {
        if self.incoming != incoming {
            self.incoming = incoming;
            cx.notify();
        }
    }

    /// Where a tab goes that is dropped at this place in the window: at the end, unless it is on the tabs.
    fn place_at(&self, mouse: Point<Pixels>) -> usize {
        let strip = self.strip.bounds();
        if mouse.y <= strip.top() - PULL || mouse.y >= strip.bottom() + PULL {
            return self.tabs.len();
        }
        let preview = self.preview_at.get();
        let shown = self.tabs.len() + usize::from(preview.is_some());
        let middles = (0..shown).filter(|i| Some(*i) != preview).filter_map(|i| self.strip.bounds_for_item(i));
        insert_at(mouse.x - self.strip.offset().x, middles.map(|b| b.center().x))
    }

    /// Moves a tab to the program's window at this place on the screen, or to a new one.
    fn move_out(&mut self, i: usize, at: Option<Point<Pixels>>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(OpenTab { page, locked: false, .. }) = self.tabs.get(i) else { return };
        let (page, only) = (page.clone(), self.tabs.len() == 1);
        let (this, here, bounds) = (cx.entity(), window.window_handle(), window.bounds());
        let size = if window.is_maximized() { WINDOW } else { bounds.size };
        let leave = {
            let page = page.clone();
            move |cx: &mut App| {
                let _ = here.update(cx, |_, window, cx| {
                    this.update(cx, |this, cx| {
                        // Without its last tab there is nothing left to show here.
                        this.for_tab |= only;
                        this.take_out(&page, window, cx);
                    });
                });
            }
        };
        // Both windows change, and this one is in use until now.
        let this = cx.entity_id();
        cx.defer(move |cx| {
            if let Some((handle, other)) = at.and_then(|at| window_at(at, this, here, cx)) {
                leave(cx);
                let _ = handle.update(cx, |_, window, cx| {
                    window.activate_window();
                    other.update(cx, |other, cx| {
                        let to = other.incoming.take().map(|i| i.to);
                        let before = other.tabs.len();
                        other.take_in(page, window, cx);
                        // Where the preview was. It was added at the end.
                        if let Some(to) = to.filter(|to| *to < before && other.tabs.len() > before) {
                            let tab = other.tabs.remove(before);
                            other.tabs.insert(to, tab);
                            other.select(to, window, cx);
                        }
                    });
                });
                return;
            }
            // With the new tab about under the mouse.
            let origin = at.map_or(bounds.origin + point(px(40.), px(40.)), |at| at - point(px(150.), px(60.)));
            let display = cx.displays().into_iter().find(|d| d.bounds().contains(&at.unwrap_or(bounds.center())));
            // The title bar is above it, and has to stay on the screen.
            let origin = display.as_ref().map_or(origin, |d| origin.max(&(d.bounds().origin + point(px(0.), px(20.)))));
            // It has a window of its own already, which goes there instead.
            if only {
                let there = here.update(cx, |_, window, _| (!window.is_maximized()).then(|| platform::move_window(window, origin)));
                if let Ok(Some(there)) = there {
                    cx.spawn(async move |_| there.await).detach();
                }
                return;
            }
            open_window(Bounds::new(origin, size), display.map(|d| d.id()), cx, move |new, window, cx| {
                leave(cx);
                new.update(cx, |new, cx| {
                    new.for_tab = true;
                    new.tabs.clear();
                    new.take_in(page, window, cx);
                });
            });
        });
    }

    /// Adds a tab that was in another window.
    fn take_in(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        match page {
            Page::Terminal(view) => {
                view.update(cx, |view, cx| view.move_to(window, cx));
                self.add(view, window, cx);
            }
            page => {
                if let Page::HostKeys(list) = &page {
                    list.update(cx, |list, cx| list.move_to(window, cx));
                }
                self.open_page(page, window, cx);
            }
        }
    }

    fn zoom(&mut self, by: f32, cx: &mut Context<Self>) {
        cx.update_global::<Shared, _>(|shared, _| {
            shared.zoom = if by == 0. { 0. } else { shared.font_size() + by - shared.store.settings.font_size };
        });
    }

    // --- Drawing

    /// The name of a page and what is in front of it.
    fn face(&self, page: &Page, cx: &App) -> (SharedString, Sign) {
        let theme = cx.theme();
        match page {
            Page::Terminal(view) => {
                let view = view.read(cx);
                let color = match &view.status {
                    Status::Connecting => theme.warning,
                    Status::Connected { .. } => theme.success,
                    Status::Closed(_) => theme.muted_foreground,
                };
                (view.title(), if view.files.is_some() { Sign::Folder(color) } else { Sign::Dot(color) })
            }
            Page::Servers => ("Servers".into(), Sign::Art(Art::Server)),
            Page::Tunnels => ("Tunnels".into(), Sign::Art(Art::Tunnels)),
            Page::Keys(_) => ("Keys".into(), Sign::Art(Art::Key)),
            Page::HostKeys(_) => ("Host keys".into(), Sign::Art(Art::HostKey)),
        }
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let this = cx.entity();
        let dragging = self.dragging.filter(|d| cx.has_active_drag() && d.from.max(d.to) < self.tabs.len());
        // The tabs in the order they are shown.
        let mut order: Vec<usize> = (0..self.tabs.len()).collect();
        if let Some(Dragging { from, to, .. }) = dragging {
            order.remove(from);
            order.insert(to, from);
        }
        let incoming = self.incoming.as_ref().filter(|i| cx.has_active_drag() && i.to <= self.tabs.len());
        let preview = incoming.filter(|i| !i.known);
        self.preview_at.set(preview.map(|i| i.to));
        let selected = incoming.map(|i| i.to).or_else(|| order.iter().position(|i| *i == self.active));
        let bar = TabBar::new("tabs")
            .track_scroll(&self.strip)
            .selected_index(selected.unwrap_or_default())
            .max_width(px(220.))
            .menu(true)
            .on_click(cx.listener(|this, i: &usize, window, cx| this.select(*i, window, cx)))
            .context_menu(move |i, menu, _, cx| tab_menu(&this, i, menu, cx));
        let mut tabs: Vec<_> = order.into_iter().enumerate().map(|(shown_at, i)| {
            let (title, sign) = self.face(&self.tabs[i].page, cx);
            let (this, that, start, over) = (cx.entity(), cx.entity(), cx.entity(), cx.entity());
            let close = (!self.tabs[i].locked).then(|| {
                Button::new(("close-tab", i)).ghost().xsmall().icon(IconName::Close).tooltip("Close").on_click(
                    move |_, window, cx| {
                        cx.stop_propagation();
                        this.update(cx, |this, cx| this.close_at(i, window, cx));
                    },
                )
            });
            Tab::new()
                .label(title.clone())
                .prefix(sign.draw().ml_2())
                .suffix(div().mr_1().children(close))
                // The place it would go to.
                .when(dragging.is_some_and(|d| d.from == i), |tab| tab.opacity(0.35))
                .on_mouse_down(MouseButton::Middle, move |_, window, cx| {
                    that.update(cx, |this, cx| this.close_at(i, window, cx));
                })
                .when(!self.tabs[i].locked, |tab| {
                    tab.on_drag(DraggedTab { title, sign, workspace: cx.weak_entity(), home: None }, move |dragged, grip, window, cx| {
                        start.update(cx, |this, cx| {
                            this.dragging = Some(Dragging { from: i, to: i, out: false, grip });
                            cx.notify();
                        });
                        let dragged = DraggedTab { home: Some(window.window_handle()), ..dragged.clone() };
                        cx.new(|_| dragged)
                    })
                })
                .on_drag_move::<DraggedTab>(move |e, window, cx| {
                    let (at, tab) = (e.event.position, e.bounds);
                    // Every tab hears this, and all are at the same height.
                    if shown_at == 0 {
                        let near = at.y > tab.top() - PULL && at.y < tab.bottom() + PULL;
                        let inside = at.x >= px(0.) && at.x < window.viewport_size().width;
                        over.update(cx, |this, cx| {
                            this.drag_tab_out(!(near && inside), cx);
                            this.preview_out(window, cx);
                        });
                    }
                    if e.bounds.contains(&e.event.position) {
                        let right_half = e.event.position.x > e.bounds.center().x;
                        over.update(cx, |this, cx| this.drag_tab_over(shown_at, right_half, cx));
                    }
                })
        }).collect();
        if let Some(i) = preview {
            let tab = Tab::new().label(i.title.clone()).prefix(i.sign.draw().ml_2()).suffix(div().mr_1());
            tabs.insert(i.to, tab.opacity(0.35));
        }
        bar.children(tabs)
    }

    fn render_bar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let button = |id: &'static str, art: Art, label: &'static str| {
            Button::new(id).ghost().small().art_label(art, label, true)
        };
        let buttons = line()
            .gap_1()
            // Windows moves the window with the rest of the bar, and would keep the clicks.
            .id("bar-buttons")
            .flex_none()
            .occlude()
            .child(button("servers", Art::Server, "Servers").on_click(
                cx.listener(|this, _, window, cx| this.open_page(Page::Servers, window, cx)),
            ))
            .child(button("overview", Art::Tunnels, "Tunnels").on_click(
                cx.listener(|this, _, window, cx| this.open_page(Page::Tunnels, window, cx)),
            ))
            .child(button("keys", Art::Key, "Keys").on_click(
                cx.listener(|this, _, window, cx| this.open_keys(window, cx)),
            ))
            .child(button("host-keys", Art::HostKey, "Host keys").on_click(
                cx.listener(|this, _, window, cx| this.open_host_keys(window, cx)),
            ))
            .child(button("settings", Art::Settings, "Settings").on_click(|_, window, cx| {
                dialogs::settings::open(window, cx);
            }))
            .child(button("about", Art::About, "About").on_click(|_, window, cx| {
                dialogs::about::open(window, cx);
            }));
        title_bar(buttons, window, cx)
    }

    fn render_servers(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (this, menu, end) = (cx.entity(), cx.entity(), cx.entity());
        let store = &Shared::get(cx).store;
        let empty = store.servers.is_empty() && store.all_folders().is_empty();
        let servers = tree(&self.tree, move |i, entry, _, _, cx| {
            let item = entry.item();
            let folder = item.is_folder();
            let icon = match (folder, entry.is_expanded()) {
                (true, true) => Art::FolderOpen,
                (true, false) => Art::Folder,
                _ => Art::Server,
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
                    .child(icon.draw())
                    .child(div().flex_1().min_w_0().truncate().child(item.label.clone()))
                    .on_mouse_down(MouseButton::Left, move |e, window, cx| {
                        if e.click_count == 2
                            && let Row::Server(id) = Row::from_id(&id)
                        {
                            // After this click is done, or the list takes the focus back.
                            let this = this.clone();
                            window.defer(cx, move |window, cx| {
                                this.update(cx, |this, cx| this.open_saved(&id, false, window, cx));
                            });
                        }
                    }),
            )
        })
        .context_menu(move |_, entry, m, window, cx| row_menu(&menu, Row::from_id(&entry.item().id), m, window, cx));
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                line()
                    .p_2()
                    .child(div().flex_1().min_w_0().child(
                        Input::new(&self.search).small().prefix(Art::Search.draw()).cleanable(true),
                    ))
                    .child(Button::new("add").small().outline().art_label(Art::New, "New server", true).on_click(
                        |_, window, cx| dialogs::server::edit(Shared::settings(cx).new_server(), true, window, cx),
                    ))
                    .child(Button::new("quick").small().outline().art_label(Art::Quick, "Quick connect", true).on_click(
                        cx.listener(|_, _, window, cx| Self::quick_connect(window, cx)),
                    )),
            )
            .child(
                div()
                    .id("servers")
                    .flex_1()
                    .min_h_0()
                    // Always leaves room to drop or right-click below the last row.
                    .pb(px(28.))
                    .on_drop(move |dragged: &DraggedFolder, _, cx| {
                        end.update(cx, |this, cx| this.drop_folder(&dragged.0, &Place::Into(String::new()), cx));
                    })
                    .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                        let row = this.tree.read(cx).selected_item().map(|i| Row::from_id(&i.id));
                        if e.keystroke.key == "enter" && let Some(Row::Server(id)) = row {
                            this.open_saved(&id, false, window, cx);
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
                    })
                    // Beside the rows, which have menus of their own.
                    .context_menu(|menu, _, _| {
                        menu.item(PopupMenuItem::new("New server...").on_click(|_, window, cx| {
                            dialogs::server::edit(Shared::settings(cx).new_server(), true, window, cx);
                        }))
                        .item(PopupMenuItem::new("New folder...").on_click(|_, window, cx| new_folder("", window, cx)))
                    }),
            )
    }

    /// What was copied or pasted and the folder being read at the left, tunnels and encryption at the right.
    fn render_status(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let view = self.active().map(|view| view.read(cx));
        let theme = cx.theme();
        let folder = view.and_then(|v| v.files.as_ref()).and_then(|files| files.read(cx).progress());
        let left = match (&self.notice, view.map(|v| &v.status)) {
            (_, Some(Status::Connected { .. })) if folder.as_ref().is_some_and(|(busy, _)| *busy) => {
                let files = view.and_then(|v| v.files.clone()).filter(|files| files.read(cx).can_stay());
                line().gap_1().children(folder.map(|(_, text)| text)).children(files.map(|files| {
                    Button::new("stay").xsmall().ghost().icon(IconName::Close).tooltip("Stop").on_click(move |_, _, cx| {
                        files.update(cx, |files, cx| files.stay(cx));
                    })
                }))
            }
            (Some((text, _)), _) => line()
                .gap_1()
                .text_color(theme.foreground)
                .child(Art::Done.draw())
                .child(text.clone()),
            (None, Some(Status::Connecting)) => line().child("Connecting..."),
            (None, Some(Status::Closed(_))) => line().child("Not connected"),
            (None, _) => line().children(folder.map(|(_, text)| text)),
        };
        let tunnels = view.filter(|v| v.files.is_none()).map(|v| tunnels::summary(&v.tunnels).unwrap_or_else(|| "Tunnels".into()));
        let place = view.map(|v| {
            let address: SharedString = overview::host_port(&v.server).into();
            let copied = address.clone();
            let parts = [
                v.link.ping.map(|ms| if ms == 0 { "<1 ms".into() } else { format!("{ms} ms") }),
                v.link.loss.map(|percent| format!("{percent}% loss")),
            ];
            line()
                .flex_none()
                .gap_3()
                .px_2()
                .child(div().id("address").child(address).context_menu(move |menu, _, _| {
                    let address = copied.clone();
                    menu.item(PopupMenuItem::new("Copy address").on_click(move |_, _, cx| {
                        shared::copy(address.to_string(), cx);
                    }))
                }))
                .children(parts.into_iter().flatten())
        });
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
            .children(place)
            .children(security.map(|(server, security)| {
                let art = if security.post_quantum() { Art::Secure } else { Art::Lock };
                Button::new("security").ghost().xsmall().art(art.draw(), true).tooltip("Connection details").on_click(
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
                self.save_closed(cx);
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

/// What is in front of a tab's name.
#[derive(Clone, Copy, PartialEq)]
enum Sign {
    Dot(Hsla),
    /// Its colour tells whether the tab is connected.
    Folder(Hsla),
    Art(Art),
}

impl Sign {
    fn draw(self) -> gpui_kit::Div {
        match self {
            Sign::Dot(color) => div().size_2().flex_none().rounded_full().bg(color),
            Sign::Folder(color) => div().flex_none().child(Icon::new(Lucide::Folder).xsmall().text_color(color)),
            Sign::Art(art) => art.draw(),
        }
    }
}

/// A tab being dragged, and what it looks like under the mouse.
#[derive(Clone)]
struct DraggedTab {
    title: SharedString,
    sign: Sign,
    workspace: WeakEntity<Workspace>,
    /// The window it comes from.
    home: Option<AnyWindowHandle>,
}

/// What a dragged tab looks like under the mouse.
fn ghost(title: SharedString, sign: Sign, cx: &App) -> gpui_kit::Div {
    line()
        .h(px(32.))
        .max_w(px(320.))
        .px_3()
        .rounded_md()
        .border_1()
        .border_color(cx.theme().ring)
        .bg(cx.theme().tab_active)
        .text_color(cx.theme().tab_active_foreground)
        .text_sm()
        .shadow_lg()
        .child(sign.draw())
        .child(div().min_w_0().truncate().child(title))
}

impl Render for DraggedTab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // GPUI draws it in every window, where the mouse was last seen there. Others have `Incoming`.
        if self.home != Some(window.window_handle()) {
            return div();
        }
        let out = self.workspace.read_with(cx, |w, _| w.tabs.len() > 1 && w.dragging.is_some_and(|d| d.out)).unwrap_or(false);
        ghost(self.title.clone(), self.sign, cx).when(out, |ghost| {
            ghost.child(div().flex_none().text_color(cx.theme().muted_foreground).child("New window"))
        })
    }
}

/// The other window of the program that is on top at this place on the screen.
fn window_at(
    at: Point<Pixels>,
    this: EntityId,
    here: AnyWindowHandle,
    cx: &mut App,
) -> Option<(AnyWindowHandle, Entity<Workspace>)> {
    let others = others(this, cx);
    let order = cx.window_stack().unwrap_or_else(|| cx.windows());
    for handle in order {
        let hit = handle.update(cx, |_, window, _| {
            let mut bounds = window.bounds();
            // The title bar is not in it.
            bounds.origin.y -= px(32.);
            bounds.size.height += px(32.);
            !platform::is_minimized(window) && bounds.contains(&at)
        });
        if hit.unwrap_or(false) {
            // On this window itself, the tab was pulled out to get a new one.
            return others.into_iter().find(|o| handle != here && o.0 == handle);
        }
    }
    None
}

/// Where a dragged tab, now shown at `to`, goes when the mouse is over the tab shown at `over`.
/// Only past the middle of that tab, or the two would keep swapping.
fn drag_target(to: usize, over: usize, right_half: bool) -> Option<usize> {
    ((over > to && right_half) || (over < to && !right_half)).then_some(over)
}

/// Where a tab from another window goes when the mouse is at `x`, given the middles of the tabs.
fn insert_at(x: Pixels, middles: impl Iterator<Item = Pixels>) -> usize {
    middles.take_while(|middle| *middle < x).count()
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
            .child(Art::Folder.draw())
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
    let Some(OpenTab { page, locked, .. }) = this.read(cx).tabs.get(i) else { return menu };
    let (page, locked, only) = (page.clone(), *locked, this.read(cx).tabs.len() == 1);
    // What every tab has.
    let end = {
        let (out, lock, close, page) = (this.clone(), this.clone(), this.clone(), page.clone());
        move |menu: PopupMenu| {
            menu.item(PopupMenuItem::new("Move to new window").disabled(only || locked).on_click(move |_, window, cx| {
                out.update(cx, |this, cx| this.move_out(i, None, window, cx));
            }))
            .item(PopupMenuItem::new(if locked { "Unlock" } else { "Lock" }).on_click(move |_, _, cx| {
                lock.update(cx, |this, cx| this.lock(&page, !locked, cx));
            }))
            .separator()
            .item(PopupMenuItem::new("Close").disabled(locked).on_click(move |_, window, cx| {
                close.update(cx, |this, cx| this.close_at(i, window, cx));
            }))
        }
    };
    let Page::Terminal(view) = page else { return end(menu) };
    let tab = view.read(cx);
    let saved = Shared::get(cx).store.server(&tab.server.id).is_some();
    let server = tab.server.clone();
    let (rename, again) = (view.clone(), view.clone());
    let (copy, beside, shown) = (this.clone(), this.clone(), this.clone());
    let files = tab.files.is_some();
    let address = overview::host_port(&server);
    let menu = menu.item(PopupMenuItem::new("Reconnect").on_click(move |_, window, cx| {
        again.update(cx, |view, cx| view.connect(cx));
        // After the menu is gone, which gives the keyboard back to whatever had it.
        let (this, view) = (shown.clone(), again.clone());
        window.defer(cx, move |window, cx| this.update(cx, |this, cx| this.show(&view, window, cx)));
    }))
    .item(PopupMenuItem::new("Duplicate").on_click({
        let server = server.clone();
        move |_, window, cx| copy.update(cx, |this, cx| this.open(server.clone(), files, window, cx))
    }))
    .when(!files, |menu| {
        let server = server.clone();
        menu.item(PopupMenuItem::new("Open SFTP").on_click(move |_, window, cx| {
            let now = Shared::get(cx).store.server(&server.id).cloned().unwrap_or_else(|| server.clone());
            beside.update(cx, |this, cx| this.open(now, true, window, cx));
        }))
    })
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
    .item(PopupMenuItem::new("Copy address").on_click(move |_, _, cx| shared::copy(address.clone(), cx)));
    end(menu)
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
            let (this, open, files, of) = (this.clone(), id.clone(), this.clone(), id.clone());
            let (edit, copy, name) = (server.clone(), server.clone(), label(&server));
            menu.item(PopupMenuItem::new("Open").on_click(move |_, window, cx| {
                this.update(cx, |this, cx| this.open_saved(&open, false, window, cx));
            }))
            .item(PopupMenuItem::new("Open SFTP").on_click(move |_, window, cx| {
                files.update(cx, |this, cx| this.open_saved(&of, true, window, cx));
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(unlock) = &self.unlock {
            let theme = cx.theme();
            let page = div().size_full().bg(theme.background).text_color(theme.foreground);
            let page = page.flex().flex_col().child(title_bar(div(), window, cx));
            return page.child(div().flex_1().min_h_0().child(unlock.clone())).into_any_element();
        }
        let content = div().flex_1().min_h_0().map(|area| match self.tabs.get(self.active).map(|t| &t.page) {
            Some(Page::Terminal(view)) => area.child(view.clone()),
            Some(Page::Keys(form)) => area.child(form.clone()),
            Some(Page::HostKeys(list)) => area.child(list.clone()),
            Some(Page::Tunnels) => {
                let mut tabs: Vec<_> = self.terminals().cloned().collect();
                for (_, other) in others(cx.entity_id(), cx) {
                    tabs.extend(other.read(cx).terminals().cloned());
                }
                tabs.retain(|t| t.read(cx).files.is_none());
                area.child(overview::page(&cx.entity(), tabs, cx))
            }
            Some(Page::Servers) => area.child(self.render_servers(cx)),
            None => area,
        });
        let panel = self.active().filter(|v| self.show_tunnels && v.read(cx).files.is_none()).map(|view| tunnels::panel(view, cx));
        let main = div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.render_bar(window, cx))
            .children((!self.tabs.is_empty()).then(|| self.render_tabs(cx)))
            .child(content)
            .children(panel)
            .child(self.render_status(cx));
        div()
            .size_full()
            .key_context("Workspace")
            // Anywhere in the window, because the tabs already show where it goes.
            .on_drop(cx.listener(|this, _: &DraggedTab, window, cx| this.drop_tab(window, cx)))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _, window, cx| {
                if cx.has_active_drag() {
                    this.drop_tab(window, cx);
                }
            }))
            .track_focus(&self.focus)
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
                this.close_at(this.active, window, cx);
            }))
            .on_action(cx.listener(|this, _: &NextTab, window, cx| this.step(1, window, cx)))
            .on_action(cx.listener(|this, _: &PreviousTab, window, cx| this.step(-1, window, cx)))
            .on_action(cx.listener(|this, _: &Bigger, _, cx| this.zoom(1., cx)))
            .on_action(cx.listener(|this, _: &Smaller, _, cx| this.zoom(-1., cx)))
            .on_action(cx.listener(|this, _: &NormalSize, _, cx| this.zoom(0., cx)))
            .child(main)
            .children(self.incoming.as_ref().filter(|_| cx.has_active_drag()).map(|i| {
                let ghost = ghost(i.title.clone(), i.sign, cx).absolute().left(i.corner.x).top(i.corner.y);
                deferred(ghost).with_priority(2000)
            }))
            .into_any_element()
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
    fn dragged_tabs_move_past_the_middle_of_others() {
        assert_eq!(drag_target(0, 1, false), None);
        assert_eq!(drag_target(0, 1, true), Some(1));
        assert_eq!(drag_target(0, 3, true), Some(3));
        // Now shown after it, so the same place does not move it back.
        assert_eq!(drag_target(1, 0, true), None);
        assert_eq!(drag_target(1, 0, false), Some(0));
        assert_eq!(drag_target(1, 1, true), None);
    }

    #[test]
    fn tabs_from_other_windows_go_between_the_middles() {
        let at = |x: f32| insert_at(px(x), [px(50.), px(150.)].into_iter());
        assert_eq!([at(10.), at(60.), at(149.), at(151.), at(900.)], [0, 1, 1, 2, 2]);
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

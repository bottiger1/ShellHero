//! One tab of a server: draws the terminal and sends it keys, mouse and pasted text, or shows the
//! server's files.

use std::{
    ops::Range,
    time::{Duration, Instant},
};

use gpui_kit::{
    AnyWindowHandle, App, Bounds, Context, ElementInputHandler, EntityInputHandler, EventEmitter,
    FocusHandle, Focusable, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    Point, Render, ScrollDelta, ScrollEvent, SharedString, Subscription, Task, UTF16Selection, Window,
    component::{
        ActiveTheme as _, IconName, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputEvent, InputState},
        menu::{ContextMenuExt as _, PopupMenuItem},
    },
    Entity, actions, canvas, div, point, prelude::*, px, size,
};
use shellhero_core::{
    APP_NAME,
    live::{self, FromTab, ToTab},
    pacer::{Pacer, WindowState, on_battery},
    ssh::{Command, End, EndKind, Event, Link, Options, Question, Security, TunnelStatus, sftp},
    store::{PqMode, Secret, Server},
    term::{self, Found, Frame, KeyPress, Mods, MouseAction},
};
use tokio::sync::{mpsc::UnboundedSender, oneshot};
use zeroize::Zeroizing;

use crate::{
    files::FilesView,
    platform,
    shared::{self, Shared},
    terminal_view::{Painter, hsla},
};

actions!(terminal, [Copy, Paste, ClearBuffer, Find, FindNext, FindPrevious, FindClose]);

/// Space around the text, so it does not touch the window's edge.
const PADDING: Pixels = px(4.);
const SCROLLBAR: Pixels = px(18.);

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Connecting,
    Connected { security: Security },
    Closed(End),
}

pub enum TabEvent {
    /// The title, status or tunnels changed.
    Changed,
    /// Only the ping or packet loss did.
    Measured,
}

enum Asking {
    HostKey { host: String, kind: String, fingerprint: String, reply: oneshot::Sender<bool> },
    Prompts {
        title: String,
        from_server: Option<String>,
        prompts: Vec<(String, Entity<InputState>)>,
        /// Which of them do not show what is typed.
        hidden: Vec<bool>,
        reply: oneshot::Sender<Vec<Zeroizing<String>>>,
        _enter: Vec<Subscription>,
    },
}

struct FindBar {
    input: Entity<InputState>,
    found: Found,
    _changes: Subscription,
}

/// Connecting again after the connection was lost.
struct Retry {
    /// How often it was tried already.
    tries: usize,
    /// When it is tried next. Nothing while it is trying, and once it worked.
    at: Option<Instant>,
    _timer: Task<()>,
}

/// A connection that lasted this long was a good one.
const GOOD: Duration = Duration::from_secs(60);

/// How often it was tried since it last worked well, or nothing when it should not go on. Only a
/// connection that worked before is made again, and only when it was lost: a wrong password or
/// another key does not get better by itself.
fn tries(end: &EndKind, lasted: Option<Duration>, tried: Option<usize>) -> Option<usize> {
    match lasted {
        _ if *end != EndKind::Lost => None,
        Some(lasted) if lasted >= GOOD => Some(0),
        Some(_) => Some(tried.unwrap_or(0)),
        None => tried,
    }
}

fn pause(tries: usize) -> Duration {
    Duration::from_secs([2, 5, 10, 30].get(tries).copied().unwrap_or(60))
}

pub struct TabView {
    pub server: Server,
    /// Shown instead of a terminal. The connection is only for these.
    pub files: Option<Entity<FilesView>>,
    /// Set when the user renamed the tab.
    pub name: Option<String>,
    pub status: Status,
    pub tunnels: Vec<TunnelStatus>,
    /// Nothing measured yet, or not connected, is empty.
    pub link: Link,
    /// Since when it is connected.
    since: Option<Instant>,
    retry: Option<Retry>,
    to: UnboundedSender<ToTab>,
    frame: Option<Box<Frame>>,
    painter: Option<Painter>,
    grid: (u16, u16, u32, u32),
    /// Where the text is, without padding.
    area: Bounds<Pixels>,
    pacer: Pacer,
    /// The terminal has been asked for a frame that has not come yet.
    asked: bool,
    waiting: Option<Task<()>>,
    asking: Option<Asking>,
    /// The username and password that just worked.
    save_offer: Option<(String, Secret)>,
    find: Option<FindBar>,
    composing: Option<String>,
    held: Option<term::Button>,
    dragging_bar: bool,
    /// The mouse is over the scrollbar.
    over_bar: bool,
    focus: FocusHandle,
    /// The window it is in. A tab can move to another one.
    window: AnyWindowHandle,
    _subscriptions: Vec<Subscription>,
    _receive: Task<()>,
}

impl EventEmitter<TabEvent> for TabView {}

impl Focusable for TabView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

fn mods(m: gpui_kit::Modifiers) -> Mods {
    Mods { ctrl: m.control, alt: m.alt, shift: m.shift, win: m.platform }
}

fn button(b: MouseButton) -> Option<term::Button> {
    match b {
        MouseButton::Left => Some(term::Button::Left),
        MouseButton::Middle => Some(term::Button::Middle),
        MouseButton::Right => Some(term::Button::Right),
        MouseButton::Navigate(_) => None,
    }
}

impl TabView {
    pub fn new(server: Server, files: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let shared = Shared::get(cx);
        let started = live::start(
            shared.runtime.clone(),
            if files { 0 } else { shared.store.settings.scrollback },
            shared.store.theme(),
        );
        let limits = Shared::settings(cx).frame_limits;
        let (to, status, receive) = match started {
            Ok((to, mut from)) => {
                let receive = cx.spawn(async move |this, cx| {
                    while let Some(message) = from.recv().await {
                        let Ok(window) = this.read_with(cx, |this, _| this.window) else { return };
                        let _ = window.update(cx, |_, window, cx| {
                            this.update(cx, |this, cx| this.receive(message, window, cx))
                        });
                    }
                    let _ = this.update(cx, |this, cx| {
                        this.closed(End {
                            kind: EndKind::Error,
                            message: "This tab stopped because of an error inside the app. Close it and open it again.".into(),
                        }, cx);
                    });
                });
                (to, Status::Connecting, receive)
            }
            Err(e) => {
                let (to, _) = tokio::sync::mpsc::unbounded_channel();
                let end = End { kind: EndKind::Error, message: format!("The tab could not start: {e}.") };
                (to, Status::Closed(end), Task::ready(()))
            }
        };
        let focus = cx.focus_handle();
        let subscriptions = Self::follow(&focus, window, cx);
        let files = files.then(|| cx.new(|cx| FilesView::new(server.id.clone(), focus.clone(), window, cx)));
        let mut this = Self {
            server,
            files,
            name: None,
            status,
            tunnels: Vec::new(),
            link: Link::default(),
            since: None,
            retry: None,
            to,
            frame: None,
            painter: None,
            grid: (0, 0, 0, 0),
            area: Bounds::default(),
            pacer: Pacer::new(limits),
            asked: false,
            waiting: None,
            asking: None,
            save_offer: None,
            find: None,
            composing: None,
            held: None,
            dragging_bar: false,
            over_bar: false,
            focus,
            window: window.window_handle(),
            _subscriptions: subscriptions,
            _receive: receive,
        };
        if this.status == Status::Connecting {
            this.connect(cx);
        }
        this
    }

    /// What the tab has to know about the window it is in.
    fn follow(focus: &FocusHandle, window: &mut Window, cx: &mut Context<Self>) -> Vec<Subscription> {
        vec![
            cx.on_focus(focus, window, |this, _, cx| this.focused(true, cx)),
            cx.on_blur(focus, window, |this, _, cx| this.focused(false, cx)),
            // Coming back to the window must not wait for the background limit.
            cx.observe_window_activation(window, |this, window, cx| {
                this.waiting = None;
                this.ask_for_frame(window, cx);
                cx.notify();
            }),
            cx.observe_window_bounds(window, |this, window, cx| this.ask_for_frame(window, cx)),
            cx.observe_global_in::<Shared>(window, |this, _, cx| {
                this.pacer.limits = Shared::settings(cx).frame_limits;
                this.painter = None;
                this.send(ToTab::Theme(Shared::get(cx).store.theme()));
                cx.notify();
            }),
        ]
    }

    /// Goes on in another window, without the connection noticing.
    pub fn move_to(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.window = window.window_handle();
        self._subscriptions = Self::follow(&self.focus, window, cx);
        self.painter = None;
        self.waiting = None;
        self.held = None;
        self.dragging_bar = false;
        self.over_bar = false;
        self.composing = None;
        if let Some(files) = &self.files {
            files.update(cx, |files, cx| files.move_to(window, cx));
        }
        // Text fields belong to the window they were made in.
        if self.find.take().is_some() {
            self.send(ToTab::FindEnd);
        }
        if let Some(Asking::Prompts { prompts, hidden, _enter, .. }) = &mut self.asking {
            let fields = prompts
                .drain(..)
                .zip(hidden.iter())
                .map(|((name, field), hidden)| (name, *hidden, field.read(cx).value()))
                .collect();
            (*prompts, *_enter) = Self::fields(fields, window, cx);
        }
        cx.notify();
    }

    /// The fields of a question, each with its name, whether it is hidden, and its text.
    fn fields(
        fields: Vec<(String, bool, SharedString)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Vec<(String, Entity<InputState>)>, Vec<Subscription>) {
        let last = fields.len().saturating_sub(1);
        let fields: Vec<_> = fields
            .into_iter()
            .map(|(name, hidden, text)| {
                (name, cx.new(|cx| InputState::new(window, cx).masked(hidden).default_value(text)))
            })
            .collect();
        let enter = (0..fields.len())
            .map(|i| {
                let next = fields.get(i + 1).map(|p| p.1.clone());
                cx.subscribe_in(&fields[i].1, window, move |this, _, e: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { .. } = e {
                        match &next {
                            Some(next) if i < last => next.update(cx, |s, cx| s.focus(window, cx)),
                            _ => this.answer(true, window, cx),
                        }
                    }
                })
            })
            .collect();
        (fields, enter)
    }

    pub fn title(&self) -> SharedString {
        let s = &self.server;
        match &self.name {
            Some(name) => name.clone().into(),
            None if s.name.is_empty() => s.host.clone().into(),
            None => s.name.clone().into(),
        }
    }

    /// An empty name goes back to the server's own.
    pub fn rename(&mut self, name: &str, cx: &mut Context<Self>) {
        self.name = (!name.is_empty()).then(|| name.to_owned());
        self.changed(cx);
    }

    /// Puts the keyboard where it is needed: a waiting question, or the terminal.
    pub fn take_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match &self.asking {
            Some(Asking::Prompts { prompts, .. }) if !prompts.is_empty() => {
                prompts[0].1.update(cx, |s, cx| s.focus(window, cx));
            }
            _ => self.focus.focus(window, cx),
        }
        self.ask_for_frame(window, cx);
    }

    pub fn is_open(&self) -> bool {
        !matches!(self.status, Status::Closed(_))
    }

    fn is_connected(&self) -> bool {
        matches!(self.status, Status::Connected { .. })
    }

    /// Whether typing goes to this tab: its terminal or a field of its question.
    fn has_keyboard(&self, window: &Window, cx: &App) -> bool {
        let field = |p: &(String, Entity<InputState>)| p.1.focus_handle(cx).is_focused(window);
        self.focus.is_focused(window)
            || matches!(&self.asking, Some(Asking::Prompts { prompts, .. }) if prompts.iter().any(field))
    }

    /// Ends the connection. A menu that was used last may keep the tab itself in memory.
    pub fn end(&mut self, cx: &mut Context<Self>) {
        // The thread ends when nobody can send to it any more.
        (self.to, _) = tokio::sync::mpsc::unbounded_channel();
        self._receive = Task::ready(());
        self.closed(End { kind: EndKind::Normal, message: "Closed.".into() }, cx);
        if let Some(files) = &self.files {
            files.update(cx, |files, cx| files.end(cx));
        }
    }

    /// What closing it would end, if anything.
    pub fn warning(&self, cx: &App) -> Option<String> {
        match &self.files {
            Some(files) => files.read(cx).warning(),
            None => self.is_open().then(|| "This tab is connected. Closing it ends the session and its tunnels.".into()),
        }
    }

    pub fn session(&self, command: Command) {
        self.send(ToTab::Session(command));
    }

    fn send(&self, message: ToTab) {
        // The thread only stops with the tab, or after an error that is already shown.
        let _ = self.to.send(message);
    }

    pub fn connect(&mut self, cx: &mut Context<Self>) {
        self.retry = None;
        self.start(cx);
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        self.since = None;
        let store = &Shared::get(cx).store;
        // It may have been edited since.
        if let Some(saved) = store.server(&self.server.id) {
            self.server = saved.clone();
        }
        let mut options = Options::new(&self.server, &store.settings, &store.keys, &store.known_hosts);
        options.files = self.files.is_some();
        self.send(ToTab::Connect(Box::new(options)));
        self.status = Status::Connecting;
        self.lose_files(cx);
        self.asking = None;
        self.save_offer = None;
        self.tunnels.clear();
        self.link = Link::default();
        self.changed(cx);
    }

    /// Connects again in a while.
    fn retry(&self, tries: usize, cx: &mut Context<Self>) -> Retry {
        let at = Instant::now() + pause(tries);
        let timer = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(500)).await;
                let waiting = this.update(cx, |this, cx| {
                    let now = Instant::now() >= at;
                    if now && let Some(retry) = &mut this.retry {
                        (retry.tries, retry.at) = (tries + 1, None);
                        this.start(cx);
                    }
                    // For the seconds that are shown.
                    cx.notify();
                    !now
                });
                if !waiting.unwrap_or(false) {
                    return;
                }
            }
        });
        Retry { tries, at: Some(at), _timer: timer }
    }

    fn stop_retrying(&mut self, cx: &mut Context<Self>) {
        self.retry = None;
        if self.is_open() {
            self.session(Command::Close);
        }
        cx.notify();
    }

    fn lose_files(&self, cx: &mut Context<Self>) {
        if let Some(files) = &self.files {
            files.update(cx, |files, cx| files.lost(cx));
        }
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        cx.emit(TabEvent::Changed);
        cx.notify();
    }

    fn closed(&mut self, end: End, cx: &mut Context<Self>) {
        let lasted = self.since.take().map(|since| since.elapsed());
        let tries = tries(&end.kind, lasted, self.retry.take().map(|retry| retry.tries));
        self.retry = tries.filter(|_| Shared::settings(cx).reconnect).map(|tries| self.retry(tries, cx));
        self.status = Status::Closed(end);
        self.lose_files(cx);
        self.asking = None;
        self.save_offer = None;
        self.tunnels.clear();
        self.link = Link::default();
        self.changed(cx);
    }

    fn receive(&mut self, message: FromTab, window: &mut Window, cx: &mut Context<Self>) {
        match message {
            FromTab::Frame(frame) => {
                // Without history there is no bar that could tell when the mouse leaves it.
                self.over_bar &= frame.position.has_history();
                self.frame = Some(frame);
                self.asked = false;
                cx.notify();
            }
            FromTab::Copy(text) => shared::copy(text, cx),
            FromTab::Found(found) => {
                if let Some(find) = &mut self.find {
                    find.found = found;
                    cx.notify();
                }
            }
            FromTab::Session(event) => match event {
                Event::Ask(question) => {
                    Self::save_host_keys(cx);
                    self.ask(question, window, cx);
                }
                Event::Connected(c) => {
                    Self::save_host_keys(cx);
                    self.status = Status::Connected { security: c.security };
                    self.since = Some(Instant::now());
                    if let Some(files) = &self.files {
                        let (ends, desk) = sftp::files();
                        self.session(Command::Files(desk));
                        files.update(cx, |files, cx| files.start(ends, cx));
                    }
                    // A saved password that is not filled in would never be used.
                    let saved = Shared::get(cx).store.server(&self.server.id).is_some_and(|s| s.fill_password);
                    self.save_offer = c.typed_password.filter(|_| saved).map(|p| (c.user, p));
                    let had_keyboard = self.has_keyboard(window, cx);
                    if self.asking.take().is_some() && had_keyboard {
                        self.focus.focus(window, cx);
                    }
                    self.changed(cx);
                }
                Event::Tunnels(tunnels) => {
                    self.tunnels = tunnels;
                    self.changed(cx);
                }
                Event::Link(link) => {
                    self.link = link;
                    cx.emit(TabEvent::Measured);
                }
                Event::Closed(end) => {
                    Self::save_host_keys(cx);
                    // Not when the user is typing in another tab or a dialog.
                    let had_keyboard = self.has_keyboard(window, cx);
                    self.closed(end, cx);
                    if had_keyboard {
                        self.focus.focus(window, cx);
                    }
                }
                Event::Output(_) | Event::Notice(_) | Event::Banner(_) => {}
            },
        }
    }

    fn ask(&mut self, question: Question, window: &mut Window, cx: &mut Context<Self>) {
        let was_focused = self.has_keyboard(window, cx);
        self.asking = Some(match question {
            Question::HostKey { host, kind, fingerprint, reply } => {
                Asking::HostKey { host, kind, fingerprint, reply }
            }
            Question::Prompts { title, from_server, prompts, reply } => {
                let hidden = prompts.iter().map(|p| !p.echo).collect();
                let fields = prompts.into_iter().map(|p| (p.text, !p.echo, SharedString::default())).collect();
                let (prompts, enter) = Self::fields(fields, window, cx);
                if was_focused && let Some((_, first)) = prompts.first() {
                    first.update(cx, |s, cx| s.focus(window, cx));
                }
                Asking::Prompts { title, from_server, prompts, hidden, reply, _enter: enter }
            }
        });
        self.changed(cx);
    }

    fn answer(&mut self, accept: bool, window: &mut Window, cx: &mut Context<Self>) {
        match self.asking.take() {
            Some(Asking::HostKey { reply, .. }) => {
                let _ = reply.send(accept);
            }
            Some(Asking::Prompts { prompts, reply, .. }) if accept => {
                let answers =
                    prompts.iter().map(|p| Zeroizing::new(p.1.read(cx).value().to_string())).collect();
                let _ = reply.send(answers);
            }
            // Dropping the reply cancels the connection.
            _ => {}
        }
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn save_password(&mut self, cx: &mut Context<Self>) {
        let Some((user, password)) = self.save_offer.take() else { return };
        let mut same = false;
        let saved = Shared::change(cx, |store| same = store.save_password(&self.server, &user, password));
        if let Err(e) = saved {
            crate::alert(&e, cx);
        } else if !same {
            crate::alert("The password was not saved, because this server's address or username was changed after connecting.", cx);
        }
        cx.notify();
    }

    fn focused(&mut self, gained: bool, cx: &mut Context<Self>) {
        self.send(ToTab::Focus(gained));
        cx.notify();
    }

    // --- Drawing

    /// Asks the terminal for its next frame, now or when the frame limits allow it.
    fn ask_for_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.asked || self.waiting.is_some() || self.files.is_some() {
            return;
        }
        let state = WindowState {
            refresh: window.refresh_interval(cx),
            foreground: window.is_window_active(),
            minimized: platform::is_minimized(window),
            on_battery: on_battery(),
        };
        let now = Instant::now();
        match self.pacer.next_draw(now, state) {
            // Restoring the window asks again.
            None => {}
            Some(at) if at <= now => {
                self.asked = true;
                self.send(ToTab::Draw);
            }
            Some(at) => {
                self.waiting = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(at - now).await;
                    let _ = this.update(cx, |this, _| {
                        this.waiting = None;
                        this.asked = true;
                        this.send(ToTab::Draw);
                    });
                }));
            }
        }
    }

    fn fit(&mut self, outer: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        if self.painter.as_ref().is_none_or(|p| p.is_stale(window)) {
            let shared = Shared::get(cx);
            let font = shared.store.settings.font.clone();
            self.painter = Some(Painter::new(font, shared.font_size(), window));
        }
        let painter = self.painter.as_ref().unwrap();
        self.area = Bounds::new(
            outer.origin + point(PADDING, PADDING),
            size(
                (outer.size.width - PADDING * 2. - SCROLLBAR).max(px(1.)),
                (outer.size.height - PADDING * 2.).max(px(1.)),
            ),
        );
        let (cols, rows) = painter.grid(self.area.size);
        let (cell_w, cell_h) = painter.cell_px();
        if self.grid != (cols, rows, cell_w, cell_h) {
            self.grid = (cols, rows, cell_w, cell_h);
            self.send(ToTab::Resize { cols, rows, cell_w, cell_h });
        }
    }

    fn paint(&mut self, outer: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let focused = self.focus.is_focused(window) && window.is_window_active();
        if let (Some(frame), Some(painter)) = (&self.frame, &mut self.painter) {
            painter.paint(frame, self.area, focused, self.composing.as_deref(), window, cx);
            // At the newest line it is only in the way.
            let wanted = frame.position.is_scrolled_up() || self.over_bar || self.dragging_bar;
            if let Some((_, thumb)) = scrollbar(frame, outer).filter(|_| wanted) {
                window.paint_quad(gpui_kit::fill(thumb, hsla(frame.fg).opacity(0.35)).corner_radii(px(5.)));
            }
        }
        self.pacer.drew(Instant::now());
        self.ask_for_frame(window, cx);
    }

    // --- Mouse

    fn cell_position(&self, at: Point<Pixels>, window: &Window) -> (f64, f64) {
        let at = (at - self.area.origin) * window.scale_factor();
        (f32::from(at.x).into(), f32::from(at.y).into())
    }

    fn mouse(&self, action: MouseAction, at: Point<Pixels>, m: gpui_kit::Modifiers, window: &Window) {
        let (x, y) = self.cell_position(at, window);
        self.send(ToTab::Mouse(term::Mouse { action, x, y, mods: mods(m) }));
    }

    fn mouse_down(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        let outer = self.outer();
        if e.button == MouseButton::Left && e.position.x >= outer.right() - SCROLLBAR {
            self.dragging_bar = true;
            self.drag_bar(e.position.y);
            return;
        }
        if let Some(b) = button(e.button) {
            // With the menu the release goes elsewhere.
            if b != term::Button::Right || self.program_has_mouse(window) {
                self.held = Some(b);
            }
            self.mouse(MouseAction::Press(b), e.position, e.modifiers, window);
        }
    }

    fn mouse_moved(&mut self, e: &MouseMoveEvent, window: &mut Window) {
        if self.dragging_bar {
            self.drag_bar(e.position.y);
        } else if self.held.is_some()
            || (self.outer().contains(&e.position) && self.frame.as_ref().is_some_and(|f| f.mouse_taken))
        {
            self.mouse(MouseAction::Move(self.held), e.position, e.modifiers, window);
        }
    }

    fn mouse_up(&mut self, e: &MouseUpEvent, window: &mut Window) {
        if std::mem::take(&mut self.dragging_bar) {
            window.refresh();
        }
        if self.held.is_some() && button(e.button) == self.held {
            let b = self.held.take().unwrap();
            self.mouse(MouseAction::Release(b), e.position, e.modifiers, window);
        }
    }

    fn outer(&self) -> Bounds<Pixels> {
        let a = self.area;
        Bounds::new(
            a.origin - point(PADDING, PADDING),
            size(a.size.width + PADDING * 2. + SCROLLBAR, a.size.height + PADDING * 2.),
        )
    }

    fn drag_bar(&self, y: Pixels) {
        if let Some(p) = self.frame.as_ref().map(|f| f.position) {
            let part = f32::from(y - self.area.top()) / f32::from(self.area.size.height);
            let top = part.clamp(0., 1.) * p.total as f32 - p.shown as f32 / 2.;
            self.send(ToTab::ScrollTo((top.max(0.) as usize).min(p.total.saturating_sub(p.shown))));
        }
    }

    fn program_has_mouse(&self, window: &Window) -> bool {
        self.frame.as_ref().is_some_and(|f| f.mouse_taken) && !window.modifiers().shift
    }

    fn wheel(&mut self, e: &ScrollEvent, window: &mut Window, _: &mut Context<Self>) {
        let rows = match e.delta {
            ScrollDelta::Lines(p) => p.y,
            ScrollDelta::Pixels(p) => {
                f32::from(p.y) / self.painter.as_ref().map_or(16., |p| f32::from(p.cell.height))
            }
        };
        let (x, y) = self.cell_position(e.position, window);
        self.send(ToTab::Wheel { rows: f64::from(-rows), x, y, mods: mods(e.modifiers) });
    }

    // --- Keys

    fn key_down(&mut self, e: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let k = &e.keystroke;
        let m = k.modifiers;
        // Windows' own shortcuts.
        if m.platform || (m.alt && !m.control && matches!(k.key.as_str(), "f4" | "space")) {
            return;
        }
        let typed = k.key_char.is_some() && !m.control && !m.alt;
        // Text comes back through the input method as `replace_text_in_range`, which also
        // takes care of dead keys and AltGr.
        if typed || e.prefer_character_input {
            return;
        }
        cx.stop_propagation();
        if let Status::Closed(_) = self.status {
            if k.key == "enter" && !e.is_held {
                self.connect(cx);
            }
            return;
        }
        // Keys pressed before login must not end up in the shell. They may be a password.
        if !self.is_connected() {
            return;
        }
        self.send(ToTab::Key(KeyPress { key: k.key.clone(), mods: mods(m), repeat: e.is_held }));
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, _: &mut Context<Self>) {
        self.send(ToTab::Copy);
    }

    fn paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_connected() && let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
            shared::notice(shared::amount("Pasted", &text), cx);
            self.send(ToTab::Paste(text));
        }
    }

    // --- History

    fn clear_buffer(&mut self, _: &ClearBuffer, _: &mut Window, cx: &mut Context<Self>) {
        self.send(ToTab::ClearBuffer);
        // Most matches are gone, so they are counted again.
        if let Some(bar) = &self.find {
            self.send(ToTab::Find(bar.input.read(cx).value().to_string()));
        }
    }

    /// Shown while the newest lines are out of sight.
    fn render_jump(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        self.frame.as_ref().filter(|f| self.files.is_none() && f.position.is_scrolled_up())?;
        Some(
            div()
                .absolute()
                .bottom_3()
                .right(SCROLLBAR + px(12.))
                .rounded(cx.theme().radius)
                .bg(cx.theme().popover)
                .shadow_md()
                // The wheel keeps scrolling the terminal under it.
                .block_mouse_except_scroll()
                .child(
                    Button::new("jump-to-latest")
                        .outline()
                        .small()
                        .icon(IconName::ArrowDown)
                        .label("Jump to latest")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.send(ToTab::ScrollToBottom);
                            this.focus.focus(window, cx);
                        })),
                ),
        )
    }

    // --- Find

    fn find(&mut self, _: &Find, window: &mut Window, cx: &mut Context<Self>) {
        let input = match &self.find {
            Some(bar) => bar.input.clone(),
            None => {
                let input = cx.new(|cx| InputState::new(window, cx).placeholder("Find"));
                let changes = cx.subscribe_in(&input, window, |this, input, e: &InputEvent, _, cx| match e {
                    InputEvent::Change => this.send(ToTab::Find(input.read(cx).value().to_string())),
                    InputEvent::PressEnter { shift, .. } => this.send(ToTab::FindStep { older: !shift }),
                    _ => {}
                });
                self.find = Some(FindBar { input: input.clone(), found: Found::default(), _changes: changes });
                input
            }
        };
        input.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    fn find_close(&mut self, _: &FindClose, window: &mut Window, cx: &mut Context<Self>) {
        if self.find.take().is_some() {
            self.send(ToTab::FindEnd);
            self.focus.focus(window, cx);
            cx.notify();
        } else {
            cx.propagate();
        }
    }

    // --- Panels over the terminal

    fn render_find(&self, bar: &FindBar, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let count = match bar.found {
            Found { total: 0, .. } => "No results".to_string(),
            Found { current, total } => format!("{current} of {total}"),
        };
        div()
            .key_context("FindBar")
            .on_action(cx.listener(Self::find_close))
            .absolute()
            .top_2()
            .right_4()
            .flex()
            .items_center()
            .gap_1()
            .p_1()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().popover)
            .shadow_md()
            .occlude()
            .child(div().w(px(200.)).child(Input::new(&bar.input).small()))
            .child(div().w(px(80.)).text_sm().text_color(cx.theme().muted_foreground).child(count))
            .child(Button::new("older").ghost().small().icon(IconName::ChevronUp).tooltip("Older (Enter)").on_click(
                cx.listener(|this, _, _, _| this.send(ToTab::FindStep { older: true })),
            ))
            .child(Button::new("newer").ghost().small().icon(IconName::ChevronDown).tooltip("Newer (Shift+Enter)").on_click(
                cx.listener(|this, _, _, _| this.send(ToTab::FindStep { older: false })),
            ))
            .child(Button::new("close-find").ghost().small().icon(IconName::Close).tooltip("Close (Esc)").on_click(
                cx.listener(|this, _, window, cx| this.find_close(&FindClose, window, cx)),
            ))
    }

    fn render_question(&self, asking: &Asking, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let muted = cx.theme().muted_foreground;
        let card = div()
            .key_context("Question")
            .flex()
            .flex_col()
            .gap_3()
            .w(px(460.))
            .max_w_full()
            .p_5()
            .rounded(cx.theme().radius_lg)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().popover)
            .text_color(cx.theme().popover_foreground)
            .shadow_lg()
            .occlude();
        let heading = |text: String| div().text_lg().font_weight(gpui_kit::FontWeight::SEMIBOLD).child(text);
        let buttons = |ok: &'static str| {
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(Button::new("cancel").label("Cancel").on_click(
                    cx.listener(|this, _, window, cx| this.answer(false, window, cx)),
                ))
                .child(Button::new("ok").primary().label(ok).on_click(
                    cx.listener(|this, _, window, cx| this.answer(true, window, cx)),
                ))
        };
        let card = match asking {
            Asking::HostKey { host, kind, fingerprint, .. } => card
                .child(heading("Unknown server".into()))
                .child(format!(
                    "{APP_NAME} has no key on record for {host}, so it cannot tell whether this is really that server. If you can, compare this fingerprint with the one the server's owner gave you."
                ))
                .child(
                    div()
                        .p_2()
                        .rounded(cx.theme().radius)
                        .bg(cx.theme().muted)
                        .font_family("Consolas")
                        .text_sm()
                        .child(kind.clone())
                        .child(fingerprint.clone()),
                )
                .child(buttons("Trust and connect")),
            Asking::Prompts { title, from_server, prompts, .. } => card
                .child(heading(title.clone()))
                .when_some(from_server.clone().filter(|t| !t.is_empty()), |card, text| {
                    card.child(
                        div()
                            .pl_2()
                            .border_l_2()
                            .border_color(cx.theme().border)
                            .child(div().text_sm().text_color(muted).child("The server says:"))
                            .children(text.lines().map(|l| div().child(l.to_owned()))),
                    )
                })
                .children(prompts.iter().map(|(text, input)| {
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(div().text_sm().child(match from_server {
                            Some(_) => format!("Server asks: {text}"),
                            None => text.clone(),
                        }))
                        .child(Input::new(input).mask_toggle())
                }))
                .child(buttons("Continue")),
        };
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .p_4()
            .bg(cx.theme().overlay)
            .occlude()
            .child(card)
    }

    fn render_bar(&self, cx: &mut Context<Self>) -> Option<gpui_kit::AnyElement> {
        let bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_3()
            .px_3()
            .py_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().secondary)
            .text_color(cx.theme().secondary_foreground)
            .text_sm();
        if self.save_offer.is_some() {
            return Some(
                bar.child(div().flex_1().min_w_0().child("Save this password, so next time you are logged in automatically?"))
                    .child(Button::new("save").small().primary().label("Save").on_click(
                        cx.listener(|this, _, window, cx| {
                            this.save_password(cx);
                            this.focus.focus(window, cx);
                        }),
                    ))
                    .child(Button::new("dismiss").small().label("Not now").on_click(cx.listener(
                        |this, _, window, cx| {
                            this.save_offer = None;
                            this.focus.focus(window, cx);
                            cx.notify();
                        },
                    )))
                    .into_any_element(),
            );
        }
        let stop = Button::new("stop-retrying").small().label("Stop").on_click(cx.listener(|this, _, window, cx| {
            this.stop_retrying(cx);
            this.focus.focus(window, cx);
        }));
        if self.status == Status::Connecting && self.retry.is_some() && self.asking.is_none() {
            return Some(bar.child(div().flex_1().child("Reconnecting...")).child(stop).into_any_element());
        }
        let Status::Closed(end) = &self.status else { return None };
        let next = self.retry.as_ref().and_then(|retry| retry.at);
        let reconnect = Button::new("reconnect").small().primary().label("Reconnect (Enter)").on_click(
            cx.listener(|this, _, window, cx| {
                this.connect(cx);
                this.focus.focus(window, cx);
            }),
        );
        let text = div().flex_1().min_w_0().flex().flex_col().gap_1();
        let danger = cx.theme().danger;
        Some(
            match &end.kind {
                EndKind::HostKeyChanged { old, new, .. } => bar
                    .border_color(danger)
                    .child(
                        text.child(
                            div().text_color(danger).font_weight(gpui_kit::FontWeight::BOLD).child(end.message.clone()),
                        )
                        .children(old.iter().map(|k| div().font_family("Consolas").child(format!("Expected {k}"))))
                        .child(div().font_family("Consolas").child(format!("Received {new}")))
                        .child("Only continue if you know why it changed, for example after reinstalling the server."),
                    )
                    .child(Button::new("forget").small().danger().label("Remove the old key").on_click(
                        cx.listener(|this, _, _, cx| this.forget_key(cx)),
                    ))
                    .child(reconnect),
                EndKind::Normal => bar.child(text.child(end.message.clone())).child(reconnect),
                EndKind::NoPostQuantum => bar
                    .child(text.child(div().text_color(danger).child(end.message.clone())))
                    .child(Button::new("allow").small().label("Allow normal encryption for this server").on_click(
                        cx.listener(|this, _, window, cx| {
                            this.allow_classical(cx);
                            this.focus.focus(window, cx);
                        }),
                    ))
                    .child(reconnect),
                _ => bar
                    .child(text.child(div().text_color(danger).child(end.message.clone())).children(next.map(|at| {
                        let left = at.saturating_duration_since(Instant::now()).as_secs_f32().ceil();
                        format!("Reconnecting in {left}s")
                    })))
                    .when(next.is_some(), |bar| bar.child(stop))
                    .child(reconnect),
            }
            .into_any_element(),
        )
    }

    /// Switches this server from Require to Prefer and connects again.
    fn allow_classical(&mut self, cx: &mut Context<Self>) {
        let id = self.server.id.clone();
        self.server.post_quantum = Some(PqMode::Prefer);
        let result = Shared::change(cx, |store| {
            if let Some(s) = store.servers.iter_mut().find(|s| s.id == id) {
                s.post_quantum = Some(PqMode::Prefer);
            }
        });
        match result {
            Ok(()) => self.connect(cx),
            Err(e) => crate::alert(&e, cx),
        }
    }

    /// Connecting adds to the accepted keys and notes when they were used.
    fn save_host_keys(cx: &mut App) {
        if let Err(e) = Shared::change(cx, |_| {}) {
            shared::notice(e, cx);
        }
    }

    /// Removes the key on record, after which connecting asks about the new one.
    fn forget_key(&mut self, cx: &mut Context<Self>) {
        let Status::Closed(End { kind: EndKind::HostKeyChanged { host, port, .. }, .. }) = &self.status else {
            return;
        };
        let (host, port) = (host.clone(), *port);
        match Shared::change(cx, |store| store.known_hosts.remove(&host, port)) {
            Ok(()) => self.connect(cx),
            Err(e) => crate::alert(&e, cx),
        }
    }
}

/// The track and thumb, when there is history to scroll.
fn scrollbar(frame: &Frame, outer: Bounds<Pixels>) -> Option<(Bounds<Pixels>, Bounds<Pixels>)> {
    let p = frame.position;
    if p.total <= p.shown || p.total == 0 {
        return None;
    }
    let track = Bounds::new(
        point(outer.right() - SCROLLBAR, outer.top()),
        size(SCROLLBAR, outer.size.height),
    );
    let h = track.size.height;
    let thumb = (h * (p.shown as f32 / p.total as f32)).max(px(24.));
    let room = (p.total - p.shown) as f32;
    let y = (h - thumb) * (p.top as f32 / room).clamp(0., 1.);
    Some((
        track,
        Bounds::new(point(track.left() + px(2.), track.top() + y), size(SCROLLBAR - px(4.), thumb)),
    ))
}

impl TabView {
    fn render_terminal(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let (measure, draw, menu) = (cx.entity(), cx.entity(), cx.entity());
        let open = self.is_connected();
        // Only for the mouse pointer and the highlight. The clicks are handled by the terminal.
        let bar = self.frame.as_ref().filter(|f| f.position.has_history()).map(|f| {
            let ink = hsla(f.fg);
            div()
                .id("scrollbar")
                .absolute()
                .top_0()
                .right_0()
                .h_full()
                .w(SCROLLBAR)
                .cursor_pointer()
                .hover(move |s| s.bg(ink.opacity(0.12)))
                .on_hover(cx.listener(|this, over, _, cx| {
                    this.over_bar = *over;
                    cx.notify();
                }))
        });
        div()
            .id("terminal")
            .key_context("Terminal")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            // A drag may leave the bar without ending.
            .map(|d| if self.dragging_bar { d.cursor_pointer() } else { d.cursor_text() })
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::clear_buffer))
            .on_action(cx.listener(Self::find))
            .on_key_down(cx.listener(Self::key_down))
            .on_any_mouse_down(cx.listener(Self::mouse_down))
            .on_scroll(cx.listener(Self::wheel))
            .child(
                canvas(
                    move |area, window, cx| measure.update(cx, |this, cx| this.fit(area, window, cx)),
                    move |area, (), window, cx| {
                        let focus = draw.read(cx).focus.clone();
                        window.handle_input(&focus, ElementInputHandler::new(area, draw.clone()), cx);
                        // On the window, so a drag keeps working outside the terminal.
                        let (moved, up) = (draw.clone(), draw.clone());
                        window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
                            if phase.bubble() {
                                moved.update(cx, |this, _| this.mouse_moved(e, window));
                            }
                        });
                        window.on_mouse_event(move |e: &MouseUpEvent, phase, window, cx| {
                            if phase.capture() {
                                up.update(cx, |this, _| this.mouse_up(e, window));
                            }
                        });
                        draw.update(cx, |this, cx| this.paint(area, window, cx));
                    },
                )
                .size_full(),
            )
            .children(bar)
            .context_menu(move |m, window, cx| {
                let this = menu.read(cx);
                if this.program_has_mouse(window) {
                    return m;
                }
                let full_screen = this.frame.as_ref().is_none_or(|f| f.full_screen);
                let has_text = this.frame.as_ref().is_some_and(|f| f.has_selection);
                m.action_context(this.focus.clone())
                    .item(PopupMenuItem::new("Paste").action(Box::new(Paste)).disabled(!open))
                    .item(PopupMenuItem::new("Copy").action(Box::new(Copy)).disabled(!has_text))
                    .separator()
                    .item(PopupMenuItem::new("Find").action(Box::new(Find)))
                    .item(
                        PopupMenuItem::new("Clear buffer")
                            .action(Box::new(ClearBuffer))
                            .disabled(full_screen),
                    )
            })
            .into_any_element()
    }
}

impl Render for TabView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let background = match (&self.files, &self.frame) {
            (Some(_), _) => cx.theme().background,
            (None, Some(frame)) => hsla(frame.bg),
            (None, None) => hsla(Shared::get(cx).store.theme().background),
        };
        let content = match &self.files {
            Some(files) => div()
                .size_full()
                .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                    let closed = matches!(this.status, Status::Closed(_));
                    if closed && e.keystroke.key == "enter" && !e.is_held && this.focus.is_focused(window) {
                        this.connect(cx);
                    }
                }))
                .child(files.clone())
                .into_any_element(),
            None => self.render_terminal(cx),
        };
        let find = self.find.as_ref().map(|bar| self.render_find(bar, cx));
        let jump = self.render_jump(cx);
        let question = self.asking.as_ref().map(|q| self.render_question(q, cx));
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(background)
            .child(div().relative().flex_1().min_h_0().child(content).children(jump).children(find).children(question))
            .children(self.render_bar(cx))
    }
}

/// Typed text and input methods. The terminal has no text of its own to offer them.
impl EntityInputHandler for TabView {
    fn text_for_range(&mut self, _: Range<usize>, _: &mut Option<Range<usize>>, _: &mut Window, _: &mut Context<Self>) -> Option<String> {
        None
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        Some(UTF16Selection { range: 0..0, reversed: false })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.composing.as_ref().map(|t| 0..t.encode_utf16().count())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.composing = None;
        cx.notify();
    }

    fn replace_text_in_range(&mut self, _: Option<Range<usize>>, text: &str, _: &mut Window, cx: &mut Context<Self>) {
        self.composing = None;
        cx.notify();
        if !text.is_empty() && self.is_connected() {
            self.send(ToTab::Text(text.to_owned()));
        }
    }

    fn replace_and_mark_text_in_range(&mut self, _: Option<Range<usize>>, text: &str, _: Option<Range<usize>>, _: &mut Window, cx: &mut Context<Self>) {
        self.composing = (!text.is_empty()).then(|| text.to_owned());
        cx.notify();
    }

    /// Where the input method puts its list of choices.
    fn bounds_for_range(&mut self, _: Range<usize>, _: Bounds<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        let cursor = self.frame.as_ref()?.cursor?;
        let cell = self.painter.as_ref()?.cell;
        Some(Bounds::new(
            self.area.origin + point(cell.width * f32::from(cursor.col), cell.height * f32::from(cursor.row)),
            cell,
        ))
    }

    fn character_index_for_point(&mut self, _: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_lost_connection_is_made_again() {
        let (short, long) = (Some(Duration::from_secs(3)), Some(GOOD));
        assert_eq!(tries(&EndKind::Lost, long, Some(7)), Some(0));
        // A server that hangs up at once is tried less and less often.
        assert_eq!(tries(&EndKind::Lost, short, Some(7)), Some(7));
        assert_eq!(tries(&EndKind::Lost, short, None), Some(0));
        assert_eq!(tries(&EndKind::Lost, None, Some(2)), Some(2));
        // The first try of the user.
        assert_eq!(tries(&EndKind::Lost, None, None), None);
        assert_eq!(tries(&EndKind::Error, None, Some(2)), None);
        assert_eq!(tries(&EndKind::Normal, long, None), None);
        assert_eq!([0, 3, 4, 100].map(|n| pause(n).as_secs()), [2, 30, 60, 60]);
    }
}

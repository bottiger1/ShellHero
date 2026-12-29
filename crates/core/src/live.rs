//! One terminal tab without its window: a thread that owns the terminal and its connection.
//!
//! The window sends [`ToTab`] messages and gets [`FromTab`] back. Frames are only built when
//! the window has asked for one with [`ToTab::Draw`], so a hidden or slow window costs nothing.

use std::{sync::Arc, time::Duration};

use tokio::{
    runtime::Handle,
    sync::{
        Semaphore,
        mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel},
    },
    time::{Instant, sleep_until},
};

use crate::{
    ssh::{self, Command, End, EndKind, Event},
    store::Theme,
    term::{Found, Frame, KeyPress, Mods, Mouse, Term},
};

#[derive(Debug)]
pub enum ToTab {
    /// Typed text.
    Text(String),
    Key(KeyPress),
    Paste(String),
    Mouse(Mouse),
    /// Rows to scroll; negative is up.
    Wheel { rows: f64, x: f64, y: f64, mods: Mods },
    Focus(bool),
    Resize { cols: u16, rows: u16, cell_w: u32, cell_h: u32 },
    Theme(Theme),
    Scroll(isize),
    ScrollTo(usize),
    /// Shows the newest lines.
    ScrollToBottom,
    /// Forgets the history and the screen, except the line with the cursor.
    ClearBuffer,
    Copy,
    SelectAll,
    Find(String),
    FindStep { older: bool },
    FindEnd,
    /// Send one frame as soon as there is something new to show.
    Draw,
    /// Connects, after closing any earlier connection. The size in the options is ignored.
    Connect(Box<ssh::Options>),
    Session(Command),
}

#[derive(Debug)]
pub enum FromTab {
    Frame(Box<Frame>),
    /// Put this on the clipboard.
    Copy(String),
    Found(Found),
    /// Anything the connection reports, except output.
    Session(Event),
}

/// How long a program may hold back drawing while it updates the screen.
const LONGEST_HOLD: Duration = Duration::from_millis(150);
const AUTOSCROLL_STEP: Duration = Duration::from_millis(30);
/// How many bytes of automatic answers may wait to be sent. A server that keeps asking but
/// never reads would otherwise fill the memory.
const REPLY_ROOM: usize = 64 * 1024;

/// Undoes what a program that was cut off may have left: mouse reporting, special keys,
/// bracketed paste, a hidden cursor and held drawing.
const CALM: &[u8] = b"\x1b7\x1b[r\x1b8\x1b[?9;1000;1002;1003;1004;1005;1006;1015;1016;1;2004;2026l\x1b[?25h\x1b[<99u\x1b[>4;0m\x1b[0m\x1b[0 q\x1b(B\x0f";

/// Starts the tab's thread. It ends when the sender is dropped.
pub fn start(
    runtime: Handle,
    scrollback: usize,
    theme: Theme,
) -> std::io::Result<(UnboundedSender<ToTab>, UnboundedReceiver<FromTab>)> {
    let (to, inbox) = unbounded_channel();
    let (out, from) = unbounded_channel();
    std::thread::Builder::new().name("tab".into()).spawn(move || {
        match Worker::new(scrollback, &theme, out.clone()) {
            Ok(worker) => runtime.clone().block_on(worker.run(runtime, inbox)),
            Err(e) => {
                let end = End { kind: EndKind::Error, message: format!("The terminal could not start: {e}.") };
                let _ = out.send(FromTab::Session(Event::Closed(end)));
            }
        }
    })?;
    Ok((to, from))
}

struct Session {
    commands: UnboundedSender<Command>,
    events: tokio::sync::mpsc::Receiver<Event>,
    reply_room: Arc<Semaphore>,
}

impl Session {
    fn new(commands: UnboundedSender<Command>, events: tokio::sync::mpsc::Receiver<Event>) -> Self {
        Self { commands, events, reply_room: Arc::new(Semaphore::new(REPLY_ROOM)) }
    }
}

struct Worker {
    term: Term,
    size: (u16, u16),
    out: UnboundedSender<FromTab>,
    session: Option<Session>,
    /// Something changed since the last frame.
    dirty: bool,
    /// The window is waiting for a frame.
    wanted: bool,
    held_since: Option<Instant>,
    autoscroll: Option<Instant>,
}

impl Worker {
    fn new(scrollback: usize, theme: &Theme, out: UnboundedSender<FromTab>) -> anyhow::Result<Self> {
        let size = (80, 24);
        let mut term = Term::new(size.0, size.1, scrollback)?;
        term.set_theme(theme)?;
        Ok(Self {
            term,
            size,
            out,
            session: None,
            dirty: true,
            wanted: false,
            held_since: None,
            autoscroll: None,
        })
    }

    async fn run(mut self, runtime: Handle, mut inbox: UnboundedReceiver<ToTab>) {
        loop {
            let wake = [self.autoscroll, self.held_since.map(|t| t + LONGEST_HOLD)]
                .into_iter()
                .flatten()
                .min();
            tokio::select! {
                // The user comes first, or a flood of output would delay Ctrl+C.
                biased;
                message = inbox.recv() => match message {
                    Some(message) => {
                        let result = self.handle(message, &runtime);
                        self.send_typed();
                        if let Err(e) = result {
                            // A failed key or click is not worth losing the tab for.
                            self.note(&format!("Terminal error: {e}"));
                        }
                    }
                    None => break,
                },
                event = async { self.session.as_mut().unwrap().events.recv().await }, if self.session.is_some() => {
                    self.session_event(event);
                    self.send_replies();
                }
                () = async { sleep_until(wake.unwrap()).await }, if wake.is_some() => self.tick(),
            }
            self.draw();
        }
        if let Some(s) = self.session.take() {
            let _ = s.commands.send(Command::Close);
        }
    }

    fn tick(&mut self) {
        if self.autoscroll.is_some_and(|t| t <= Instant::now()) {
            let more = self.term.autoscroll().unwrap_or(false);
            self.autoscroll = more.then(|| Instant::now() + AUTOSCROLL_STEP);
            self.dirty = true;
        }
    }

    fn handle(&mut self, message: ToTab, runtime: &Handle) -> anyhow::Result<()> {
        let t = &mut self.term;
        match message {
            ToTab::Draw => {
                self.wanted = true;
                return Ok(());
            }
            ToTab::Text(text) => t.text(&text)?,
            ToTab::Key(key) => t.key(&key)?,
            ToTab::Paste(text) => t.paste(&text)?,
            ToTab::Mouse(m) => {
                if let Some(text) = t.mouse(m)? {
                    let _ = self.out.send(FromTab::Copy(text));
                }
                if self.autoscroll.is_none() {
                    self.autoscroll = Some(Instant::now());
                }
            }
            ToTab::Wheel { rows, x, y, mods } => t.wheel(rows, x, y, mods)?,
            ToTab::Focus(gained) => t.focus(gained)?,
            ToTab::Resize { cols, rows, cell_w, cell_h } => {
                t.resize(cols, rows, cell_w, cell_h)?;
                if self.size != (cols, rows) {
                    self.size = (cols, rows);
                    self.command(Command::Resize { cols, rows });
                }
            }
            ToTab::Theme(theme) => t.set_theme(&theme)?,
            ToTab::Scroll(rows) => t.scroll(rows)?,
            ToTab::ScrollTo(top) => t.scroll_to(top)?,
            ToTab::ScrollToBottom => t.scroll_to_bottom()?,
            ToTab::ClearBuffer => t.clear_buffer()?,
            ToTab::Copy => {
                if let Some(text) = t.selected_text() {
                    let _ = self.out.send(FromTab::Copy(text));
                }
            }
            ToTab::SelectAll => t.select_all()?,
            ToTab::Find(text) => {
                let found = t.find(&text)?;
                let _ = self.out.send(FromTab::Found(found));
            }
            ToTab::FindStep { older } => {
                let found = t.find_step(older)?;
                let _ = self.out.send(FromTab::Found(found));
            }
            ToTab::FindEnd => t.find_end(),
            ToTab::Connect(mut options) => {
                self.command(Command::Close);
                prepare(&mut self.term);
                (options.cols, options.rows) = self.size;
                let (commands, events) = ssh::connect(*options, runtime);
                self.session = Some(Session::new(commands, events));
            }
            ToTab::Session(command) => self.command(command),
        }
        self.dirty = true;
        Ok(())
    }

    fn command(&self, command: Command) {
        if let Some(s) = &self.session {
            let _ = s.commands.send(command);
        }
    }

    fn session_event(&mut self, event: Option<Event>) {
        let event = event.unwrap_or_else(|| {
            Event::Closed(End { kind: EndKind::Error, message: "The connection stopped unexpectedly.".into() })
        });
        match event {
            Event::Output(data) => {
                self.term.write(&data);
                self.dirty = true;
            }
            Event::Notice(text) => self.note(&text),
            Event::Banner(text) => {
                if !text.is_empty() {
                    self.note(&format!("Message from the server:\n{text}"));
                }
            }
            Event::Closed(end) => {
                self.session = None;
                self.term.write(CALM);
                self.dirty = true;
                let _ = self.out.send(FromTab::Session(Event::Closed(end)));
            }
            other => {
                let _ = self.out.send(FromTab::Session(other));
            }
        }
    }

    /// Shows a line from the app in the terminal, dimmed.
    fn note(&mut self, text: &str) {
        for line in text.lines() {
            let line: String = line.chars().filter(|c| !c.is_control()).collect();
            self.term.write(format!("\x1b[0;2m{line}\x1b[0m\r\n").as_bytes());
        }
        self.dirty = true;
    }

    /// Sends what the user typed or pasted. Never dropped.
    fn send_typed(&mut self) {
        let data = self.term.take_replies();
        if !data.is_empty() {
            self.command(Command::Input(data));
        }
    }

    /// Sends the terminal's automatic answers to what the server just asked.
    fn send_replies(&mut self) {
        let data = self.term.take_replies();
        if data.is_empty() {
            return;
        }
        let Some(s) = &self.session else { return };
        let bytes = u32::try_from(data.len()).unwrap_or(u32::MAX);
        if let Ok(permit) = s.reply_room.clone().try_acquire_many_owned(bytes) {
            let _ = s.commands.send(Command::Reply(data, permit));
        }
    }

    fn draw(&mut self) {
        if !(self.dirty && self.wanted) {
            return;
        }
        if self.term.holding() {
            let since = *self.held_since.get_or_insert_with(Instant::now);
            if since.elapsed() < LONGEST_HOLD {
                return;
            }
        }
        self.held_since = None;
        if let Ok(frame) = self.term.frame() {
            (self.dirty, self.wanted) = (false, false);
            let _ = self.out.send(FromTab::Frame(Box::new(frame)));
        }
    }
}

/// Before a new connection: leaves the full-screen page and starts on a fresh line.
fn prepare(term: &mut Term) {
    term.write(b"\x1b[?1049l");
    term.write(CALM);
    if term.frame().is_ok_and(|f| f.cursor.is_none_or(|c| c.col > 0)) {
        term.write(b"\r\n");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ssh::tests::{Setup, Shell, TestServer, options},
        store::built_in,
    };

    struct Tab {
        to: UnboundedSender<ToTab>,
        from: UnboundedReceiver<FromTab>,
    }

    impl Tab {
        fn open(server: &TestServer) -> Self {
            let options = options(server);
            options.known_hosts.add("127.0.0.1", server.port, &server.key);
            let (to, from) = start(Handle::current(), 1000, built_in()[0].clone()).unwrap();
            to.send(ToTab::Resize { cols: 40, rows: 10, cell_w: 10, cell_h: 20 }).unwrap();
            to.send(ToTab::Connect(Box::new(options))).unwrap();
            Self { to, from }
        }

        async fn next(&mut self) -> FromTab {
            tokio::time::timeout(Duration::from_secs(20), self.from.recv()).await.expect("nothing happened").expect("tab ended")
        }

        async fn event(&mut self, wanted: impl Fn(&Event) -> bool) -> Event {
            loop {
                if let FromTab::Session(e) = self.next().await
                    && wanted(&e)
                {
                    return e;
                }
            }
        }

        async fn shows(&mut self, wanted: &str) -> Box<Frame> {
            loop {
                self.to.send(ToTab::Draw).unwrap();
                if let FromTab::Frame(f) = self.next().await
                    && f.rows.iter().any(|r| r.iter().map(|r| r.text.as_str()).collect::<String>().contains(wanted))
                {
                    return f;
                }
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn type_and_see_it() {
        let server = TestServer::start(Setup::default()).await;
        let mut tab = Tab::open(&server);
        tab.event(|e| matches!(e, Event::Connected(_))).await;
        tab.shows("xterm-256color 40x10").await;
        tab.to.send(ToTab::Text("hello".into())).unwrap();
        tab.shows("hello").await;
        tab.to.send(ToTab::Resize { cols: 50, rows: 12, cell_w: 10, cell_h: 20 }).unwrap();
        tab.shows("resized 50x12").await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn frames_come_only_when_asked_for() {
        let server = TestServer::start(Setup { shell: Shell::Flood, ..Default::default() }).await;
        let mut tab = Tab::open(&server);
        tab.event(|e| matches!(e, Event::Connected(_))).await;
        async fn frames(tab: &mut Tab) -> usize {
            tokio::time::sleep(Duration::from_millis(200)).await;
            std::iter::from_fn(|| tab.from.try_recv().ok()).filter(|m| matches!(m, FromTab::Frame(_))).count()
        }
        assert_eq!(frames(&mut tab).await, 0);
        tab.to.send(ToTab::Draw).unwrap();
        assert_eq!(frames(&mut tab).await, 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn dropped_tab_keeps_its_text_and_reconnects() {
        let server = TestServer::start(Setup::default()).await;
        let mut tab = Tab::open(&server);
        tab.event(|e| matches!(e, Event::Connected(_))).await;
        // As if a full-screen program with mouse support was running.
        tab.to.send(ToTab::Text("\x1b[?1000h\x1b[?2004h\x1b[>1u\x1b[?25lbefore".into())).unwrap();
        assert!(tab.shows("before").await.mouse_taken);
        server.cut();
        tab.event(|e| matches!(e, Event::Closed(_))).await;
        let f = tab.shows("before").await;
        assert!(!f.mouse_taken && f.cursor.is_some());
        let again = options(&server);
        again.known_hosts.add("127.0.0.1", server.port, &server.key);
        tab.to.send(ToTab::Connect(Box::new(again))).unwrap();
        tab.event(|e| matches!(e, Event::Connected(_))).await;
        tab.to.send(ToTab::Text("after".into())).unwrap();
        let f = tab.shows("after").await;
        assert!(f.rows.iter().any(|r| r.iter().any(|r| r.text.contains("before"))));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn reconnects_while_connected() {
        let server = TestServer::start(Setup::default()).await;
        let mut tab = Tab::open(&server);
        tab.event(|e| matches!(e, Event::Connected(_))).await;
        tab.event(|e| matches!(e, Event::Link(l) if l.ping.is_some() && l.loss == Some(0))).await;
        let again = options(&server);
        again.known_hosts.add("127.0.0.1", server.port, &server.key);
        tab.to.send(ToTab::Connect(Box::new(again))).unwrap();
        // The end of the first connection is not reported, or the tab would look closed.
        tab.event(|e| {
            assert!(!matches!(e, Event::Closed(_)));
            matches!(e, Event::Connected(_))
        })
        .await;
        tab.to.send(ToTab::Text("after".into())).unwrap();
        tab.shows("after").await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_program_can_hold_drawing_but_not_for_long() {
        let server = TestServer::start(Setup::default()).await;
        let mut tab = Tab::open(&server);
        tab.event(|e| matches!(e, Event::Connected(_))).await;
        tab.shows("40x10").await;
        tab.to.send(ToTab::Text("\x1b[?2026hheld".into())).unwrap();
        let start = Instant::now();
        tab.shows("held").await;
        assert!(start.elapsed() >= LONGEST_HOLD);
    }

    #[test]
    fn a_nagging_server_cannot_fill_the_memory() {
        let (out, _from) = unbounded_channel();
        let mut worker = Worker::new(100, &built_in()[0], out).unwrap();
        let (commands, mut queue) = unbounded_channel();
        let (_events, events) = tokio::sync::mpsc::channel(1);
        worker.session = Some(Session::new(commands, events));
        let nag = bytes::Bytes::from(b"\x1b[c".repeat(1000));
        for _ in 0..200 {
            worker.session_event(Some(Event::Output(nag.clone())));
            worker.send_replies();
        }
        let mut waiting = Vec::new();
        while let Ok(command) = queue.try_recv() {
            waiting.push(command);
        }
        let size: usize = waiting.iter().map(|c| if let Command::Reply(d, _) = c { d.len() } else { 0 }).sum();
        assert!(size > 0 && size <= REPLY_ROOM, "{size}");
        // Once the server reads them, answers flow again.
        waiting.clear();
        worker.session_event(Some(Event::Output(nag)));
        worker.send_replies();
        assert!(matches!(queue.try_recv(), Ok(Command::Reply(..))));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn closing_the_tab_ends_everything() {
        let server = TestServer::start(Setup::default()).await;
        let mut tab = Tab::open(&server);
        tab.event(|e| matches!(e, Event::Connected(_))).await;
        let Tab { to, mut from, .. } = tab;
        drop(to);
        let end = async { while from.recv().await.is_some() {} };
        tokio::time::timeout(Duration::from_secs(5), end).await.unwrap();
    }
}

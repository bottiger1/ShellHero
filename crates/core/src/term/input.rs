//! Turns keys, mouse and pasted text into what the program expects, and handles selection.

use std::time::{Duration, Instant};

use anyhow::Result;
use libghostty_vt::{
    effect::ClipboardMime,
    fmt::{Format, Formatter},
    focus,
    key::{self, Key},
    mode::Mode,
    mouse,
    paste,
    point::{Coordinate, Point, Space},
    screen::Screen,
    selection::gesture::{
        Autoscroll, AutoscrollTickEvent, DragEvent, Geometry, Gesture, PressEvent, ReleaseEvent,
    },
};

use super::{Replies, Term};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
}

impl Mods {
    fn encode(self) -> key::Mods {
        let mut out = key::Mods::empty();
        out.set(key::Mods::CTRL, self.ctrl);
        out.set(key::Mods::ALT, self.alt);
        out.set(key::Mods::SHIFT, self.shift);
        out.set(key::Mods::SUPER, self.win);
        out
    }
}

/// A key that is not plain typed text. `key` is GPUI's name for it, such as "up" or "c".
#[derive(Clone, Debug)]
pub struct KeyPress {
    pub key: String,
    pub mods: Mods,
    pub repeat: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Middle,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseAction {
    Press(Button),
    Release(Button),
    /// With the button held, if any.
    Move(Option<Button>),
}

/// Positions are device pixels from the top left cell.
#[derive(Clone, Copy, Debug)]
pub struct Mouse {
    pub action: MouseAction,
    pub x: f64,
    pub y: f64,
    pub mods: Mods,
}

pub(super) struct Input {
    keys: key::Encoder<'static>,
    mouse: mouse::Encoder<'static>,
    gesture: Gesture<'static>,
    press: PressEvent<'static>,
    drag: DragEvent<'static>,
    release: ReleaseEvent<'static>,
    tick: AutoscrollTickEvent<'static>,
    started: Instant,
    /// Whether the press that is being held went to the program.
    to_program: bool,
    /// The last place the mouse was while selecting.
    last: (f64, f64),
    wheel: f64,
}

impl Input {
    pub(super) fn new() -> Result<Self> {
        let mut press = PressEvent::new()?;
        press.set_repeat_interval(Some(Duration::from_millis(500)))?;
        let mut mouse = mouse::Encoder::new()?;
        mouse.set_track_last_cell(true);
        Ok(Self {
            keys: key::Encoder::new()?,
            mouse,
            gesture: Gesture::new()?,
            press,
            drag: DragEvent::new()?,
            release: ReleaseEvent::new()?,
            tick: AutoscrollTickEvent::new()?,
            started: Instant::now(),
            to_program: false,
            last: (0., 0.),
            wheel: 0.,
        })
    }
}

/// The key, the character it gives without Shift, and whether the name already means Shift.
fn lookup(name: &str) -> (Key, Option<char>, bool) {
    let named = match name {
        "up" => Key::ArrowUp,
        "down" => Key::ArrowDown,
        "left" => Key::ArrowLeft,
        "right" => Key::ArrowRight,
        "home" => Key::Home,
        "end" => Key::End,
        "pageup" => Key::PageUp,
        "pagedown" => Key::PageDown,
        "insert" => Key::Insert,
        "delete" => Key::Delete,
        "enter" => Key::Enter,
        "tab" => Key::Tab,
        "escape" => Key::Escape,
        "backspace" => Key::Backspace,
        "f1" => Key::F1,
        "f2" => Key::F2,
        "f3" => Key::F3,
        "f4" => Key::F4,
        "f5" => Key::F5,
        "f6" => Key::F6,
        "f7" => Key::F7,
        "f8" => Key::F8,
        "f9" => Key::F9,
        "f10" => Key::F10,
        "f11" => Key::F11,
        "f12" => Key::F12,
        "space" => return (Key::Space, Some(' '), false),
        _ => Key::Unidentified,
    };
    if named != Key::Unidentified {
        return (named, None, false);
    }
    let mut chars = name.chars();
    let (Some(ch), None) = (chars.next(), chars.next()) else {
        return (Key::Unidentified, None, false);
    };
    const SHIFTED: &str = "~!@#$%^&*()_+{}|:\"<>?";
    const PLAIN: &str = "`1234567890-=[]\\;',./";
    let (base, shift) = match SHIFTED.chars().position(|c| c == ch) {
        Some(i) => (PLAIN.chars().nth(i).unwrap_or(ch), true),
        None if ch.is_ascii_uppercase() => (ch.to_ascii_lowercase(), true),
        None => (ch, false),
    };
    const KEYS: [Key; 47] = [
        Key::A, Key::B, Key::C, Key::D, Key::E, Key::F, Key::G, Key::H, Key::I, Key::J, Key::K,
        Key::L, Key::M, Key::N, Key::O, Key::P, Key::Q, Key::R, Key::S, Key::T, Key::U, Key::V,
        Key::W, Key::X, Key::Y, Key::Z, Key::Digit0, Key::Digit1, Key::Digit2, Key::Digit3,
        Key::Digit4, Key::Digit5, Key::Digit6, Key::Digit7, Key::Digit8, Key::Digit9,
        Key::Backquote, Key::Minus, Key::Equal, Key::BracketLeft, Key::BracketRight,
        Key::Backslash, Key::Semicolon, Key::Quote, Key::Comma, Key::Period, Key::Slash,
    ];
    let key = "abcdefghijklmnopqrstuvwxyz0123456789`-=[]\\;',./"
        .find(base)
        .map_or(Key::Unidentified, |i| KEYS[i]);
    (key, Some(base), shift)
}

impl Term {
    fn send(&mut self, bytes: &[u8]) {
        if let Ok(replies) = self.terminal.effect_handler_mut::<Replies>() {
            replies.out.extend_from_slice(bytes);
        }
    }

    fn typed(&mut self) -> Result<()> {
        self.clear_selection()?;
        self.scroll_to_bottom()
    }

    /// Ordinary typed text, including what an input method produced.
    pub fn text(&mut self, text: &str) -> Result<()> {
        self.typed()?;
        self.send(text.as_bytes());
        Ok(())
    }

    pub fn key(&mut self, press: &KeyPress) -> Result<()> {
        let mut out = Vec::new();
        self.encode_key(press, &mut out)?;
        if !out.is_empty() {
            self.typed()?;
            self.send(&out);
        }
        Ok(())
    }

    fn encode_key(&mut self, press: &KeyPress, out: &mut Vec<u8>) -> Result<()> {
        let (key, base, implied_shift) = lookup(&press.key);
        let mods = Mods { shift: press.mods.shift || implied_shift, ..press.mods };
        let mut event = key::Event::new()?;
        event
            .set_action(if press.repeat { key::Action::Repeat } else { key::Action::Press })
            .set_key(key)
            .set_mods(mods.encode());
        if let Some(base) = base {
            let text = if implied_shift {
                press.key.clone()
            } else if mods.shift {
                base.to_uppercase().collect()
            } else {
                base.to_string()
            };
            event.set_unshifted_codepoint(base).set_utf8(Some(text));
        }
        self.input
            .keys
            .set_options_from_terminal(&self.terminal)
            .encode_to_vec(&event, out)?;
        // Ghostty gives some Ctrl keys, such as Ctrl+[ and Ctrl+I, longer codes that only newer
        // programs know. Unless the program asked for those, send what every terminal sends.
        if mods.ctrl
            && out.starts_with(b"\x1b[")
            && out.ends_with(b"u")
            && self.terminal.kitty_keyboard_flags()?.is_empty()
            && let Some(base @ ('a'..='z' | '[' | '\\' | ']')) = base
        {
            out.clear();
            if mods.alt {
                out.push(0x1b);
            }
            out.push(base as u8 & 0x1f);
        }
        Ok(())
    }

    /// Pastes text the way the program asked for it. Control characters are removed.
    pub fn paste(&mut self, text: &str) -> Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        self.typed()?;
        self.terminal.paste(
            paste::Options::new().with_allow_unsafe(true),
            &[ClipboardMime::new(b"text/plain")],
            |_, out| out.write_all(text.as_bytes()),
        )?;
        Ok(())
    }

    pub fn focus(&mut self, gained: bool) -> Result<()> {
        if self.terminal.mode(Mode::FOCUS_EVENT)? {
            let mut buf = [0; 16];
            let event = if gained { focus::Event::Gained } else { focus::Event::Lost };
            let n = event.encode(&mut buf)?;
            self.send(&buf[..n]);
        }
        Ok(())
    }

    /// Handles a mouse event. Returns text that should go on the clipboard.
    pub fn mouse(&mut self, m: Mouse) -> Result<Option<String>> {
        let (cols, rows) = (f64::from(self.cols), f64::from(self.height));
        let (cw, ch) = (f64::from(self.cell.0), f64::from(self.cell.1));
        // Inside the grid, for finding the cell. Dragging outside is seen in `m.y`.
        let x = m.x.clamp(0., (cols * cw - 1.).max(0.));
        let y = m.y.clamp(0., (rows * ch - 1.).max(0.));
        let tracking = self.terminal.is_mouse_tracking()?;
        match m.action {
            MouseAction::Press(_) => self.input.to_program = tracking && !m.mods.shift,
            MouseAction::Move(None) => self.input.to_program = tracking,
            _ => {}
        }
        if self.input.to_program {
            let (action, button) = match m.action {
                MouseAction::Press(b) => (mouse::Action::Press, Some(b)),
                MouseAction::Release(b) => (mouse::Action::Release, Some(b)),
                MouseAction::Move(b) => (mouse::Action::Motion, b),
            };
            let button = button.map(|b| match b {
                Button::Left => mouse::Button::Left,
                Button::Middle => mouse::Button::Middle,
                Button::Right => mouse::Button::Right,
            });
            self.send_mouse(action, button, x, y, m.mods)?;
            return Ok(None);
        }

        let cell = Coordinate { x: (x / cw) as u16, y: (y / ch) as u32 };
        let t = &self.terminal;
        let input = &mut self.input;
        match m.action {
            MouseAction::Press(Button::Left) => {
                let at = t.grid_ref(Point::Viewport(cell))?;
                let selection = input
                    .press
                    .set_repeat_distance(Some(cw))?
                    .set_time(Some(input.started.elapsed()))?
                    .set_position(m.x, m.y)?
                    .apply(&mut input.gesture, t, at)?;
                t.set_selection(selection)?;
            }
            MouseAction::Move(Some(Button::Left)) => {
                input.last = (m.x, m.y);
                let at = t.grid_ref(Point::Viewport(cell))?;
                let selection = input
                    .drag
                    .set_rectangle(Some(m.mods.alt))?
                    .set_position(m.x, m.y)?
                    .apply(&mut input.gesture, t, at, geometry(self.cols, self.height, self.cell))?;
                t.set_selection(selection)?;
            }
            MouseAction::Release(Button::Left) => {
                let at = t.grid_ref(Point::Viewport(cell)).ok();
                input.release.apply(&mut input.gesture, t, at)?;
                return Ok(self.selected_text());
            }
            MouseAction::Press(Button::Middle) => {
                let Some(old) = t.selection()? else {
                    return Ok(None);
                };
                let at = t.grid_ref(Point::Viewport(cell))?;
                let place = |r| {
                    Ok::<_, anyhow::Error>(
                        t.point_from_grid_ref(r, Space::Screen)?.map(|p| (p.y, p.x)),
                    )
                };
                let (a, b, here) = (place(old.start())?, place(old.end())?, place(at)?);
                let (first, last) =
                    if a <= b { (old.start(), old.end()) } else { (old.end(), old.start()) };
                // Move the end that is on the clicked side.
                let new = if here < a.min(b) {
                    t.select(at, last, old.rectangle())
                } else {
                    t.select(first, at, old.rectangle())
                };
                t.set_selection(Some(new))?;
                return Ok(self.selected_text());
            }
            _ => {}
        }
        Ok(None)
    }

    fn send_mouse(
        &mut self,
        action: mouse::Action,
        button: Option<mouse::Button>,
        x: f64,
        y: f64,
        mods: Mods,
    ) -> Result<()> {
        let mut event = mouse::Event::new()?;
        event
            .set_action(action)
            .set_button(button)
            .set_mods(mods.encode())
            .set_position(mouse::Position { x: x as f32, y: y as f32 });
        let mut out = Vec::new();
        self.input
            .mouse
            .set_options_from_terminal(&self.terminal)
            .set_any_button_pressed(button.is_some() && action != mouse::Action::Release)
            .set_size(mouse::EncoderSize {
                screen_width: u32::from(self.cols) * self.cell.0,
                screen_height: u32::from(self.height) * self.cell.1,
                cell_width: self.cell.0,
                cell_height: self.cell.1,
                padding_top: 0,
                padding_bottom: 0,
                padding_left: 0,
                padding_right: 0,
            })?
            .encode_to_vec(&event, &mut out)?;
        self.send(&out);
        Ok(())
    }

    /// Turns the wheel by this many rows; negative is up. Fractions add up.
    pub fn wheel(&mut self, rows: f64, x: f64, y: f64, mods: Mods) -> Result<()> {
        if rows * self.input.wheel < 0. {
            self.input.wheel = 0.;
        }
        self.input.wheel += rows;
        let program = !mods.shift && self.terminal.is_mouse_tracking()?;
        // Programs count wheel clicks, which are three rows each.
        let step = if program { 3. } else { 1. };
        let n = (self.input.wheel / step).trunc();
        if n == 0. {
            return Ok(());
        }
        self.input.wheel -= n * step;
        let count = (n.abs() as usize).min(100);
        if program {
            let button = if n < 0. { mouse::Button::Four } else { mouse::Button::Five };
            for _ in 0..count {
                self.send_mouse(mouse::Action::Press, Some(button), x.max(0.), y.max(0.), mods)?;
            }
        } else if self.terminal.active_screen()? == Screen::Alternate
            && self.terminal.mode(Mode::ALT_SCROLL)?
        {
            // Full-screen programs without mouse support, such as less, get arrow keys.
            let key = if n < 0. { "up" } else { "down" };
            let press = KeyPress { key: key.into(), mods: Mods::default(), repeat: false };
            let mut out = Vec::new();
            self.encode_key(&press, &mut out)?;
            self.send(&out.repeat(count));
        } else {
            self.scroll(n as isize)?;
        }
        Ok(())
    }

    /// While selecting past the top or bottom edge, scrolls one step. Call it a few dozen
    /// times a second for as long as it returns true.
    pub fn autoscroll(&mut self) -> Result<bool> {
        let up = match self.input.gesture.query(&self.terminal).autoscroll()? {
            Autoscroll::Up => true,
            Autoscroll::Down => false,
            _ => return Ok(false),
        };
        // The engine scrolls by one row itself.
        let (x, y) = self.input.last;
        let col = (x / f64::from(self.cell.0)).clamp(0., f64::from(self.cols.saturating_sub(1)));
        let row = if up { 0 } else { u32::from(self.height.saturating_sub(1)) };
        let selection = self.input.tick.set_position(x, y)?.apply(
            &mut self.input.gesture,
            &self.terminal,
            Coordinate { x: col as u16, y: row },
            geometry(self.cols, self.height, self.cell),
        )?;
        if selection.is_some() {
            self.terminal.set_selection(selection)?;
        }
        Ok(true)
    }

    pub fn clear_selection(&mut self) -> Result<()> {
        self.terminal.set_selection(None)?;
        Ok(())
    }

    pub fn select_all(&mut self) -> Result<()> {
        self.terminal.set_selection(self.terminal.select_all()?)?;
        Ok(())
    }

    /// The selected text, with wrapped lines joined and trailing spaces removed.
    pub fn selected_text(&self) -> Option<String> {
        let selection = self.terminal.selection().ok()??;
        let mut formatter = Formatter::new(&self.terminal).ok()?;
        formatter.set_format(Format::Plain).ok()?;
        formatter.set_trim(true).ok()?;
        formatter.set_unwrap(!selection.rectangle()).ok()?;
        formatter.set_selection(Some(selection)).ok()?;
        let text = String::from_utf8_lossy(&formatter.format_alloc(None).ok()?).into_owned();
        (!text.is_empty()).then_some(text)
    }
}

fn geometry(cols: u16, rows: u16, cell: (u32, u32)) -> Geometry {
    Geometry {
        columns: cols.into(),
        cell_width: cell.0,
        padding_left: 0,
        screen_height: u32::from(rows) * cell.1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn term(text: &str) -> Term {
        let mut t = Term::new(20, 5, 100).unwrap();
        t.resize(20, 5, 10, 20).unwrap();
        t.write(text.as_bytes());
        t
    }

    /// "ctrl-alt-shift-x"
    fn sent(t: &mut Term, keys: &str) -> String {
        let mut mods = Mods::default();
        let mut key = keys;
        loop {
            if let Some(k) = key.strip_prefix("ctrl-") {
                (mods.ctrl, key) = (true, k);
            } else if let Some(k) = key.strip_prefix("alt-") {
                (mods.alt, key) = (true, k);
            } else if let Some(k) = key.strip_prefix("shift-") {
                (mods.shift, key) = (true, k);
            } else {
                break;
            }
        }
        t.key(&KeyPress { key: key.into(), mods, repeat: false }).unwrap();
        t.take_replies().escape_ascii().to_string()
    }

    fn mouse(t: &mut Term, action: MouseAction, col: f64, row: f64, mods: Mods) -> Option<String> {
        t.mouse(Mouse { action, x: col * 10., y: row * 20. + 10., mods }).unwrap()
    }

    fn drag(t: &mut Term, from: (f64, f64), to: (f64, f64), mods: Mods) -> Option<String> {
        mouse(t, MouseAction::Press(Button::Left), from.0, from.1, mods);
        mouse(t, MouseAction::Move(Some(Button::Left)), to.0, to.1, mods);
        mouse(t, MouseAction::Release(Button::Left), to.0, to.1, mods)
    }

    #[test]
    fn keys() {
        let mut t = term("");
        for (key, bytes) in [
            ("ctrl-c", "\\x03"),
            ("ctrl-w", "\\x17"),
            ("ctrl-t", "\\x14"),
            ("ctrl-space", "\\x00"),
            ("ctrl-[", "\\x1b"),
            ("ctrl-\\", "\\x1c"),
            ("ctrl-]", "\\x1d"),
            ("ctrl-_", "\\x1f"),
            ("ctrl-i", "\\t"),
            ("ctrl-m", "\\r"),
            ("ctrl-h", "\\x08"),
            ("ctrl-shift-a", "\\x01"),
            ("ctrl-alt-c", "\\x1b\\x03"),
            ("ctrl-2", "\\x00"),
            ("ctrl-/", "\\x1f"),
            ("ctrl-backspace", "\\x08"),
            ("enter", "\\r"),
            ("tab", "\\t"),
            ("shift-tab", "\\x1b[Z"),
            ("escape", "\\x1b"),
            ("backspace", "\\x7f"),
            ("alt-backspace", "\\x1b\\x7f"),
            ("alt-b", "\\x1bb"),
            ("alt-shift-b", "\\x1bB"),
            ("alt-.", "\\x1b."),
            ("alt-<", "\\x1b<"),
            ("alt-enter", "\\x1b\\r"),
            ("up", "\\x1b[A"),
            ("ctrl-left", "\\x1b[1;5D"),
            ("shift-up", "\\x1b[1;2A"),
            ("home", "\\x1b[H"),
            ("pageup", "\\x1b[5~"),
            ("delete", "\\x1b[3~"),
            ("insert", "\\x1b[2~"),
            ("f1", "\\x1bOP"),
            ("f5", "\\x1b[15~"),
            ("f12", "\\x1b[24~"),
            ("shift-f5", "\\x1b[15;2~"),
            ("menu", ""),
        ] {
            assert_eq!(sent(&mut t, key), bytes, "{key}");
        }
        t.write(b"\x1b[>1u");
        assert_eq!(sent(&mut t, "ctrl-["), "\\x1b[91;5u");
        t.write(b"\x1b[<u\x1b[?1h");
        assert_eq!(sent(&mut t, "up"), "\\x1bOA");
        assert_eq!(sent(&mut t, "home"), "\\x1bOH");
    }

    #[test]
    fn typing_returns_to_the_newest_line() {
        let mut t = term(&"x\r\n".repeat(50));
        t.scroll(-10).unwrap();
        t.text("é").unwrap();
        assert_eq!(t.take_replies(), "é".as_bytes());
        let p = t.frame().unwrap().position;
        assert_eq!(p.top + p.shown, p.total);
    }

    #[test]
    fn paste() {
        let mut t = term("");
        t.paste("one\r\ntwo\n").unwrap();
        let plain = t.take_replies();
        assert!(!plain.contains(&b'\n'), "{}", plain.escape_ascii());
        t.write(b"\x1b[?2004h");
        t.paste("one\ntwo").unwrap();
        assert_eq!(t.take_replies(), b"\x1b[200~one\ntwo\x1b[201~");
        // Text cannot end the paste early and run commands.
        t.paste("a\x1b[201~\nrm").unwrap();
        let out = t.take_replies();
        assert_eq!(out.iter().filter(|b| **b == 0x1b).count(), 2, "{}", out.escape_ascii());
        let big = "0123456789abcdef\n".repeat(100_000);
        t.paste(&big).unwrap();
        assert_eq!(t.take_replies().len(), big.len() + 12);
    }

    #[test]
    fn select_by_dragging() {
        let mut t = term("hello world\r\nsecond line");
        let none = Mods::default();
        assert_eq!(drag(&mut t, (0., 0.), (4.9, 0.), none).as_deref(), Some("hello"));
        let f = t.frame().unwrap();
        assert!(f.has_selection);
        assert_eq!((f.rows[0][0].text.as_str(), f.rows[0][0].bg.is_some()), ("hello", true));
        assert_eq!(drag(&mut t, (6., 0.), (5.9, 1.), none).as_deref(), Some("world\nsecond"));
        let alt = Mods { alt: true, ..none };
        assert_eq!(drag(&mut t, (0., 0.), (2.9, 1.), alt).as_deref(), Some("hel\nsec"));
        // A plain click selects nothing and clears the old selection.
        assert_eq!(drag(&mut t, (15., 3.), (15., 3.), none), None);
        assert!(!t.frame().unwrap().has_selection);
        assert!(t.frame().unwrap().rows[0].iter().all(|r| r.bg.is_none()));
    }

    #[test]
    fn select_words_and_lines() {
        let mut t = term("hello world\r\nsecond line");
        let click = |t: &mut Term| drag(t, (7., 0.), (7., 0.), Mods::default());
        assert_eq!(click(&mut t), None);
        assert_eq!(click(&mut t).as_deref(), Some("world"));
        assert_eq!(click(&mut t).as_deref(), Some("hello world"));
    }

    #[test]
    fn middle_click_extends() {
        let mut t = term("hello world\r\nsecond line");
        let none = Mods::default();
        assert_eq!(mouse(&mut t, MouseAction::Press(Button::Middle), 3., 0., none), None);
        drag(&mut t, (6., 0.), (8.9, 0.), none);
        let extend = |t: &mut Term, col, row| mouse(t, MouseAction::Press(Button::Middle), col, row, none);
        assert_eq!(extend(&mut t, 5.5, 1.).as_deref(), Some("world\nsecond"));
        assert_eq!(extend(&mut t, 10.5, 0.).as_deref(), Some("world"));
        assert_eq!(extend(&mut t, 0.5, 0.).as_deref(), Some("hello world"));
    }

    #[test]
    fn wrapped_lines_copy_as_one() {
        let mut t = term("abcdefghijklmnopqrstuvwxyz");
        assert_eq!(
            drag(&mut t, (0., 0.), (5.9, 1.), Mods::default()).as_deref(),
            Some("abcdefghijklmnopqrstuvwxyz")
        );
    }

    #[test]
    fn dragging_past_the_edge_scrolls() {
        let lines: Vec<_> = (0..30).map(|i| format!("line{i:02}")).collect();
        let mut t = term(&lines.join("\r\n"));
        let none = Mods::default();
        assert!(!t.autoscroll().unwrap());
        mouse(&mut t, MouseAction::Press(Button::Left), 6., 4., none);
        t.mouse(Mouse { action: MouseAction::Move(Some(Button::Left)), x: 0., y: -30., mods: none }).unwrap();
        for _ in 0..10 {
            assert!(t.autoscroll().unwrap());
        }
        let text = t
            .mouse(Mouse { action: MouseAction::Release(Button::Left), x: 0., y: -30., mods: none })
            .unwrap()
            .unwrap();
        assert!(text.starts_with("line15\n") && text.ends_with("line29"), "{text}");
        assert!(!t.autoscroll().unwrap());
    }

    #[test]
    fn programs_can_take_the_mouse() {
        let mut t = term("hello world\x1b[?1002h\x1b[?1006h");
        let none = Mods::default();
        assert!(t.frame().unwrap().mouse_taken);
        assert_eq!(drag(&mut t, (1.5, 0.), (4.5, 1.), none), None);
        assert_eq!(
            t.take_replies().escape_ascii().to_string(),
            "\\x1b[<0;2;1M\\x1b[<32;5;2M\\x1b[<0;5;2m"
        );
        t.wheel(-3., 0., 0., none).unwrap();
        assert_eq!(t.take_replies(), b"\x1b[<64;1;1M");
        // Shift takes it back.
        let shift = Mods { shift: true, ..none };
        assert_eq!(drag(&mut t, (0., 0.), (4.9, 0.), shift).as_deref(), Some("hello"));
        assert!(t.take_replies().is_empty());
    }

    #[test]
    fn wheel() {
        let mut t = term(&"x\r\n".repeat(50));
        let none = Mods::default();
        let bottom = t.frame().unwrap().position.top;
        t.wheel(-1.5, 0., 0., none).unwrap();
        t.wheel(-1.5, 0., 0., none).unwrap();
        assert_eq!(t.frame().unwrap().position.top, bottom - 3);
        t.write(b"\x1b[?1049h");
        t.wheel(2., 0., 0., none).unwrap();
        assert_eq!(t.take_replies(), b"\x1b[B\x1b[B");
    }

    #[test]
    fn focus_is_reported_only_when_asked() {
        let mut t = term("");
        t.focus(true).unwrap();
        assert!(t.take_replies().is_empty());
        t.write(b"\x1b[?1004h");
        t.focus(true).unwrap();
        t.focus(false).unwrap();
        assert_eq!(t.take_replies(), b"\x1b[I\x1b[O");
    }
}

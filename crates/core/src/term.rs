//! Terminal state on top of Ghostty's engine, turned into frames the window can draw.

use std::sync::Arc;

use anyhow::Result;
use libghostty_vt::{
    Terminal,
    color::PaletteIndex,
    effect::{
        ConformanceLevel, DeviceAttributeFeature, DeviceAttributes, DeviceType,
        OnDeviceAttributes, OnPtyWrite, OnSize, OnXtversion, PrimaryDeviceAttributes,
        SecondaryDeviceAttributes, TertiaryDeviceAttributes,
    },
    mode::Mode,
    render::{CellIterator, Dirty, RenderState, RowIterator},
    report::SizeReportSize,
    point::{Coordinate, Point},
    screen::Screen,
    style::{StyleColor, Underline},
    terminal::{Boundary, CursorStyle, ScrollViewport},
};

use crate::store::Theme;

mod find;
mod input;

pub use find::Found;
pub use input::{Button, KeyPress, Mods, Mouse, MouseAction};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl From<libghostty_vt::color::Rgb> for Rgb {
    fn from(c: libghostty_vt::color::Rgb) -> Self {
        Rgb(c.r, c.g, c.b)
    }
}

/// Neighbouring cells that look the same.
///
/// Either every cell holds exactly one character (`text.chars().count() == cells`),
/// or the run is a single wide or combined character.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    pub col: u16,
    pub cells: u16,
    pub text: String,
    pub fg: Rgb,
    pub bg: Option<Rgb>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    /// One wide or combined character, drawn as a unit.
    pub cluster: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    Block,
    Bar,
    Underline,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub col: u16,
    pub row: u16,
    pub color: Rgb,
    pub shape: Shape,
}

/// Where the view is in the history, in rows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Position {
    pub top: usize,
    pub shown: usize,
    pub total: usize,
}

impl Position {
    /// There are lines above the screen.
    pub fn has_history(&self) -> bool {
        self.total > self.shown
    }

    /// Scrolled up, so the newest lines are out of sight.
    pub fn is_scrolled_up(&self) -> bool {
        self.top + self.shown < self.total
    }
}

/// Everything needed to draw the terminal once. Cheap to clone.
#[derive(Clone, Debug)]
pub struct Frame {
    pub cols: u16,
    pub rows: Vec<Arc<Vec<Run>>>,
    pub cursor: Option<Cursor>,
    pub fg: Rgb,
    pub bg: Rgb,
    pub position: Position,
    /// The program wants mouse clicks for itself.
    pub mouse_taken: bool,
    pub has_selection: bool,
    /// A program such as vim shows a page of its own.
    pub full_screen: bool,
}

/// Far more than 10,000 ordinary lines need.
pub const MAX_HISTORY_BYTES: usize = 256 << 20;
/// Longest text drawn in one cell. Real characters, joined emoji included, are shorter.
const MAX_CELL_BYTES: usize = 64;

#[derive(Default)]
struct Replies {
    out: Vec<u8>,
    size: Option<SizeReportSize>,
}

impl OnPtyWrite for Replies {
    fn on_pty_write(&mut self, _: &Terminal<'_>, data: &[u8]) {
        self.out.extend_from_slice(data);
    }
}

impl OnSize for Replies {
    fn on_size(&mut self, _: &Terminal<'_>) -> Option<SizeReportSize> {
        self.size
    }
}

impl OnXtversion for Replies {
    fn on_xtversion<'t>(&mut self, _: &'t Terminal<'_>) -> Option<&'t [u8]> {
        Some(crate::APP_NAME.as_bytes())
    }
}

// vim, tmux and others ask this at start and wait for the answer.
impl OnDeviceAttributes for Replies {
    fn on_device_attributes(&mut self, _: &Terminal<'_>) -> Option<DeviceAttributes> {
        const PRIMARY: PrimaryDeviceAttributes = PrimaryDeviceAttributes::new(
            ConformanceLevel::VT220,
            &[DeviceAttributeFeature::ANSI_COLOR],
        );
        Some(DeviceAttributes {
            primary: PRIMARY,
            secondary: SecondaryDeviceAttributes {
                device_type: DeviceType::VT220,
                firmware_version: 1,
                rom_cartridge: 0,
            },
            tertiary: TertiaryDeviceAttributes::default(),
        })
    }
}

/// History is trimmed in blocks of a few hundred lines, so keep some spare: the user never
/// gets fewer lines than they asked for.
const SPARE_LINES: usize = 1000;

/// About how much memory a full history takes. Ghostty keeps lines in blocks of one size, and
/// how much of a block a line takes depends on the width, not on the text. Measured.
pub fn history_bytes(cols: u16, lines: usize) -> usize {
    let lines = if lines == 0 { 0 } else { lines.saturating_add(SPARE_LINES) };
    lines.saturating_mul(line_bytes(cols)).saturating_add(BLOCK).min(MAX_HISTORY_BYTES)
}

/// About how many lines fit in the most memory a history may use.
pub fn most_history_lines(cols: u16) -> usize {
    (MAX_HISTORY_BYTES - BLOCK) / line_bytes(cols) - SPARE_LINES
}

const BLOCK: usize = 397_312;

fn line_bytes(cols: u16) -> usize {
    usize::from(cols) * 86 / 10 + 8
}

pub struct Term {
    terminal: Terminal<'static>,
    render: RenderState<'static>,
    rows: RowIterator<'static>,
    cells: CellIterator<'static>,
    cache: Vec<Arc<Vec<Run>>>,
    cols: u16,
    height: u16,
    cell: (u32, u32),
    selection_bg: Option<Rgb>,
    bold_is_bright: bool,
    recolor: bool,
    input: input::Input,
    find: Option<find::Find>,
    /// The buffer is to be cleared once the server has finished the sequence it is sending.
    clear_pending: bool,
    /// Columns to highlight in each row, as last drawn.
    marks: Vec<Vec<(u16, u16)>>,
}

impl Term {
    pub fn new(cols: u16, rows: u16, scrollback_lines: usize) -> Result<Self> {
        let mut terminal = Terminal::new(cols, rows)?;
        let spare = if scrollback_lines == 0 { 0 } else { SPARE_LINES };
        terminal.set_scrollback_max_lines(scrollback_lines.saturating_add(spare))?;
        // Ghostty also limits history by memory, by default to a few hundred lines. Allow
        // enough for the lines asked for, but never let a hostile server use it all.
        terminal.set_scrollback_max_bytes(MAX_HISTORY_BYTES)?;
        terminal
            .register_effects(Replies::default())?
            .with_on_pty_write()?
            .with_on_size()?
            .with_on_xtversion()?
            .with_on_device_attributes()?;
        Ok(Self {
            terminal,
            render: RenderState::new()?,
            rows: RowIterator::new()?,
            cells: CellIterator::new()?,
            cache: Vec::new(),
            cols,
            height: rows,
            cell: (8, 16),
            selection_bg: None,
            bold_is_bright: false,
            recolor: false,
            input: input::Input::new()?,
            find: None,
            clear_pending: false,
            marks: Vec::new(),
        })
    }

    pub fn set_theme(&mut self, theme: &Theme) -> Result<()> {
        let c = |c: Rgb| libghostty_vt::color::Rgb { r: c.0, g: c.1, b: c.2 };
        let mut palette = libghostty_vt::color::Palette::default();
        for (i, color) in theme.colors.iter().enumerate() {
            palette.set(PaletteIndex(i as u8), c(*color));
        }
        self.terminal
            .set_default_fg_color(Some(c(theme.foreground)))?
            .set_default_bg_color(Some(c(theme.background)))?
            .set_default_cursor_color(Some(c(theme.cursor)))?
            .set_default_color_palette(Some(palette))?;
        self.selection_bg = Some(theme.selection);
        self.bold_is_bright = theme.bold_is_bright;
        self.recolor = true;
        Ok(())
    }

    /// The program asked for drawing to wait until its update is complete.
    pub fn holding(&self) -> bool {
        self.terminal.mode(Mode::SYNC_OUTPUT).unwrap_or(false)
    }

    pub fn write(&mut self, mut data: &[u8]) {
        if self.clear_pending {
            match self.terminal.vt_write_until(data, Boundary::GROUND) {
                Ok(Some(stop)) => {
                    data = &data[stop.consumed..];
                    self.clear_now();
                }
                // Still in the middle, and all of it was taken.
                Ok(None) => return,
                Err(_) => self.clear_pending = false,
            }
        }
        self.terminal.vt_write(data);
    }

    /// Forgets the history and the screen, except the line with the cursor, which moves to the top.
    /// A full-screen program keeps its page, as it would not know that it is gone.
    pub fn clear_buffer(&mut self) -> Result<()> {
        // The next search starts at the newest match again.
        self.find = None;
        self.terminal.set_selection(None)?;
        self.scroll_to_bottom()?;
        // In the middle of a sequence from the server this would break both.
        if self.terminal.is_vt_ground()? {
            self.clear_now();
        } else {
            self.clear_pending = true;
        }
        Ok(())
    }

    fn clear_now(&mut self) {
        self.clear_pending = false;
        if self.is_full_screen() {
            return;
        }
        let (first, last) = self.cursor_line();
        let height = u32::from(self.height);
        let (x, y) = (self.terminal.cursor_x().unwrap_or(0), self.terminal.cursor_y().unwrap_or(0));
        let mut out = String::new();
        if first > 0 {
            out += &format!("\x1b[H\x1b[{first}M");
        }
        let kept = last - first + 1;
        if kept < height {
            out += &format!("\x1b[{}H\x1b[J", kept + 1);
        }
        out += &format!("\x1b[{};{}H\x1b[3J", u32::from(y) - first + 1, x + 1);
        self.terminal.vt_write(out.as_bytes());
    }

    /// The first and last row of the line the cursor is in. A long one takes several.
    fn cursor_line(&self) -> (u32, u32) {
        let row = |y: u32| self.terminal.grid_ref(Point::Active(Coordinate { x: 0, y })).and_then(|r| r.row());
        let y = u32::from(self.terminal.cursor_y().unwrap_or(0));
        let (mut first, mut last) = (y, y);
        while first > 0 && row(first).and_then(|r| r.is_wrap_continuation()).unwrap_or(false) {
            first -= 1;
        }
        while last + 1 < u32::from(self.height) && row(last).and_then(|r| r.is_wrapped()).unwrap_or(false) {
            last += 1;
        }
        (first, last)
    }

    /// A program such as vim shows a page of its own.
    fn is_full_screen(&self) -> bool {
        self.terminal.active_screen().is_ok_and(|s| s == Screen::Alternate)
    }

    pub fn resize(&mut self, cols: u16, rows: u16, cell_w: u32, cell_h: u32) -> Result<()> {
        (self.cols, self.height, self.cell) = (cols, rows, (cell_w.max(1), cell_h.max(1)));
        if let Ok(replies) = self.terminal.effect_handler_mut::<Replies>() {
            replies.size = Some(SizeReportSize {
                rows,
                columns: cols,
                cell_width: cell_w,
                cell_height: cell_h,
            });
        }
        Ok(self.terminal.resize(cols, rows, cell_w, cell_h).map(|_| ())?)
    }

    /// Scrolls the view through history. Negative is up.
    pub fn scroll(&mut self, delta_rows: isize) -> Result<()> {
        Ok(self.terminal.scroll_viewport(ScrollViewport::Delta(delta_rows))?)
    }

    /// Shows the row this far from the start of the history.
    pub fn scroll_to(&mut self, top: usize) -> Result<()> {
        Ok(self.terminal.scroll_viewport(ScrollViewport::Row(top))?)
    }

    pub fn scroll_to_bottom(&mut self) -> Result<()> {
        Ok(self.terminal.scroll_viewport(ScrollViewport::Bottom)?)
    }

    /// Bytes to send to the program: what the user typed, and answers such as cursor reports.
    pub fn take_replies(&mut self) -> Vec<u8> {
        self.terminal
            .effect_handler_mut::<Replies>()
            .map(|r| std::mem::take(&mut r.out))
            .unwrap_or_default()
    }

    /// Rows held, including scrollback.
    pub fn total_rows(&self) -> Result<usize> {
        Ok(self.terminal.total_rows()?)
    }

    /// Builds the current frame. Rows that did not change keep the same `Arc`.
    pub fn frame(&mut self) -> Result<Frame> {
        let marks = match &mut self.find {
            Some(find) => find.marks(&self.terminal, self.height)?,
            None => Vec::new(),
        };
        let bar = self.terminal.scrollbar()?;
        let mouse_taken = self.terminal.is_mouse_tracking()?;
        let has_selection = self.terminal.selection()?.is_some();
        let full_screen = self.is_full_screen();
        let snapshot = self.render.update(&self.terminal)?;
        let colors = snapshot.colors()?;
        let (def_fg, def_bg) = (Rgb::from(colors.foreground), Rgb::from(colors.background));
        let dirty = snapshot.dirty()?;
        let height = usize::from(snapshot.rows()?);
        let selection_bg = self.selection_bg.unwrap_or_else(|| mix(def_fg, def_bg));
        let mark_bg = mix(selection_bg, def_bg);
        let recolor = std::mem::take(&mut self.recolor);
        let rebuild_all = recolor || dirty == Dirty::Full || self.cache.len() != height;
        let marks_changed = marks != self.marks;
        self.cache.resize_with(height, Default::default);

        if rebuild_all || marks_changed || dirty != Dirty::Clean {
            let mut text = String::new();
            let mut rows = self.rows.update(&snapshot)?;
            let mut y = 0;
            while let Some(row) = rows.next() {
                let row_marks = marks.get(y).map_or(&[][..], Vec::as_slice);
                let old_marks = self.marks.get(y).map_or(&[][..], Vec::as_slice);
                if rebuild_all || row_marks != old_marks || row.dirty()? {
                    let selected = row.selection()?;
                    let mut runs: Vec<Run> = Vec::new();
                    let mut col = 0u16;
                    let mut cells = self.cells.update(row)?;
                    while let Some(cell) = cells.next() {
                        let here = col;
                        col += 1;
                        let len = cell.graphemes_len()?;
                        let mut fg = cell.fg_color()?.map_or(def_fg, Rgb::from);
                        let mut bg = cell.bg_color()?.map(Rgb::from);
                        let (mut bold, mut italic, mut underline, mut strike) =
                            (false, false, false, false);
                        let mut hidden = false;
                        if cell.has_styling()? {
                            let s = cell.style()?;
                            if self.bold_is_bright
                                && s.bold
                                && let StyleColor::Palette(PaletteIndex(n @ 0..8)) = s.fg_color
                            {
                                fg = colors.palette[usize::from(n) + 8].into();
                            }
                            if s.inverse {
                                let old = fg;
                                fg = bg.unwrap_or(def_bg);
                                bg = Some(old);
                            }
                            if s.faint {
                                fg = mix(fg, bg.unwrap_or(def_bg));
                            }
                            (bold, italic, strike) = (s.bold, s.italic, s.strikethrough);
                            underline = s.underline != Underline::None;
                            hidden = s.invisible;
                        }
                        if selected.is_some_and(|s| (s.start_x..=s.end_x).contains(&here)) {
                            bg = Some(selection_bg);
                        } else if row_marks.iter().any(|m| (m.0..=m.1).contains(&here)) {
                            bg = Some(mark_bg);
                        }
                        if len == 0 && bg.is_none() && !underline && !strike {
                            continue;
                        }
                        if len == 0 || hidden {
                            text.clear();
                            text.push(' ');
                        } else {
                            cell.graphemes_utf8(&mut text)?;
                            text.truncate(text.floor_char_boundary(MAX_CELL_BYTES));
                        }
                        let wide = len > 0 && cell.raw_cell()?.wide()? == libghostty_vt::screen::CellWide::Wide;
                        let cluster = wide || (len > 1 && !hidden);
                        if let Some(last) = runs.last_mut()
                            && !cluster
                            && !last.cluster
                            && last.col + last.cells == here
                            && last.fg == fg
                            && last.bg == bg
                            && (last.bold, last.italic, last.underline, last.strike)
                                == (bold, italic, underline, strike)
                        {
                            last.cells += 1;
                            last.text.push_str(&text);
                            continue;
                        }
                        // The second half of a wide character has no text of its own.
                        if len == 0
                            && let Some(last) = runs.last()
                            && last.cluster
                            && last.col + last.cells > here
                        {
                            continue;
                        }
                        runs.push(Run {
                            col: here,
                            cells: if wide { 2 } else { 1 },
                            text: text.clone(),
                            fg,
                            bg,
                            bold,
                            italic,
                            underline,
                            strike,
                            cluster,
                        });
                    }
                    if *self.cache[y] != runs {
                        self.cache[y] = Arc::new(runs);
                    }
                }
                y += 1;
            }
        }
        snapshot.clean()?;
        self.marks = marks;

        let c = snapshot.cursor()?;
        let cursor = c.viewport.filter(|_| c.visible).map(|v| Cursor {
            col: v.x,
            row: v.y,
            color: colors.cursor.map_or(def_fg, Rgb::from),
            shape: match c.visual_style {
                CursorStyle::Bar => Shape::Bar,
                CursorStyle::Underline => Shape::Underline,
                _ => Shape::Block,
            },
        });
        Ok(Frame {
            cols: self.cols,
            rows: self.cache.clone(),
            cursor,
            fg: def_fg,
            bg: def_bg,
            position: Position {
                top: bar.offset as usize,
                shown: bar.len as usize,
                total: bar.total as usize,
            },
            mouse_taken,
            has_selection,
            full_screen,
        })
    }
}

fn mix(a: Rgb, b: Rgb) -> Rgb {
    let m = |x: u8, y: u8| ((u16::from(x) + u16::from(y)) / 2) as u8;
    Rgb(m(a.0, b.0), m(a.1, b.1), m(a.2, b.2))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello() {
        let mut t = Term::new(80, 24, 100).unwrap();
        t.write(b"Hello, \x1b[1;32mworld");
        let f = t.frame().unwrap();
        assert_eq!(f.rows.len(), 24);
        assert_eq!(f.rows[0][0].text, "Hello, ");
        let w = &f.rows[0][1];
        assert_eq!((w.text.as_str(), w.col, w.cells, w.bold), ("world", 7, 5, true));
        assert_ne!(w.fg, f.fg);
        assert_eq!(f.cursor.unwrap().col, 12);
    }

    #[test]
    fn wide() {
        let mut t = Term::new(80, 24, 100).unwrap();
        t.write("你a".as_bytes());
        let f = t.frame().unwrap();
        assert_eq!((f.rows[0][0].text.as_str(), f.rows[0][0].cells), ("你", 2));
        assert_eq!((f.rows[0][1].text.as_str(), f.rows[0][1].col), ("a", 2));
        assert_eq!(f.rows[0].len(), 2);
    }

    #[test]
    fn wide_with_background_has_no_stray_half() {
        let mut t = Term::new(80, 24, 100).unwrap();
        t.write("\x1b[41m你a".as_bytes());
        let f = t.frame().unwrap();
        assert_eq!(f.rows[0].len(), 2);
        assert!(f.rows[0].iter().all(|r| r.bg.is_some()));
    }

    #[test]
    fn inverse_swaps_colours() {
        let mut t = Term::new(80, 24, 100).unwrap();
        t.write(b"\x1b[7mx");
        let f = t.frame().unwrap();
        assert_eq!((f.rows[0][0].fg, f.rows[0][0].bg), (f.bg, Some(f.fg)));
    }

    #[test]
    fn replies() {
        let mut t = Term::new(80, 24, 100).unwrap();
        t.write(b"\x1b[6n");
        assert_eq!(t.take_replies(), b"\x1b[1;1R");
        assert!(t.take_replies().is_empty());
    }

    #[test]
    fn answers_what_programs_ask_at_start() {
        let mut t = Term::new(80, 24, 100).unwrap();
        t.resize(100, 30, 9, 20).unwrap();
        t.write(b"\x1b[c");
        assert_eq!(t.take_replies(), b"\x1b[?62;22c");
        t.write(b"\x1b[18t");
        assert_eq!(t.take_replies(), b"\x1b[8;30;100t");
        t.write(b"\x1b[>q");
        assert_eq!(t.take_replies(), format!("\x1bP>|{}\x1b\\", crate::APP_NAME).as_bytes());
    }

    #[test]
    fn servers_cannot_touch_the_clipboard_or_read_the_title() {
        let mut t = Term::new(80, 24, 100).unwrap();
        t.write(b"\x1b]52;c;aGk=\x07\x1b]52;c;?\x07");
        t.write(b"\x1b]2;rm -rf\x07\x1b[21t");
        assert!(t.take_replies().is_empty());
    }

    #[test]
    fn theme_colours_apply_to_text_already_shown() {
        let mut t = Term::new(80, 24, 100).unwrap();
        t.write(b"plain \x1b[1;31mred");
        t.frame().unwrap();
        let mut theme = crate::store::built_in()[0].clone();
        theme.colors[1] = Rgb(1, 2, 3);
        theme.colors[9] = Rgb(4, 5, 6);
        theme.background = Rgb(7, 7, 7);
        theme.bold_is_bright = false;
        t.set_theme(&theme).unwrap();
        let f = t.frame().unwrap();
        assert_eq!((f.bg, f.rows[0][1].fg), (Rgb(7, 7, 7), Rgb(1, 2, 3)));
        theme.bold_is_bright = true;
        t.set_theme(&theme).unwrap();
        assert_eq!(t.frame().unwrap().rows[0][1].fg, Rgb(4, 5, 6));
    }

    #[test]
    fn cursor_shapes() {
        let mut t = Term::new(80, 24, 100).unwrap();
        assert_eq!(t.frame().unwrap().cursor.unwrap().shape, Shape::Block);
        t.write(b"\x1b[6 q");
        assert_eq!(t.frame().unwrap().cursor.unwrap().shape, Shape::Bar);
        t.write(b"\x1b[4 q");
        assert_eq!(t.frame().unwrap().cursor.unwrap().shape, Shape::Underline);
    }

    #[test]
    fn unchanged_rows_are_shared() {
        let mut t = Term::new(80, 24, 100).unwrap();
        t.write(b"one\r\ntwo\r\nthree");
        let a = t.frame().unwrap();
        t.write(b"\x1b[2;1HTWO");
        let b = t.frame().unwrap();
        assert!(Arc::ptr_eq(&a.rows[0], &b.rows[0]));
        assert!(Arc::ptr_eq(&a.rows[2], &b.rows[2]));
        assert_eq!(b.rows[1][0].text, "TWO");
    }

    #[test]
    fn scrolls_into_history() {
        let mut t = Term::new(80, 5, 100).unwrap();
        for i in 0..20 {
            t.write(format!("line{i}\r\n").as_bytes());
        }
        t.frame().unwrap();
        t.scroll(-3).unwrap();
        assert_eq!(t.frame().unwrap().rows[0][0].text, "line13");
    }

    fn lines(t: &mut Term) -> Vec<String> {
        t.frame().unwrap().rows.iter().map(|r| r.iter().map(|r| r.text.as_str()).collect()).collect()
    }

    #[test]
    fn clearing_keeps_only_the_line_with_the_cursor() {
        let mut t = Term::new(80, 5, 100).unwrap();
        for i in 0..20 {
            t.write(format!("line{i}\r\n").as_bytes());
        }
        // The cursor is in the middle of what is typed.
        t.write(b"$ prompt\x1b[3D");
        t.scroll(-3).unwrap();
        let p = t.frame().unwrap().position;
        assert!(p.has_history() && p.is_scrolled_up());
        t.clear_buffer().unwrap();
        assert_eq!(lines(&mut t), ["$ prompt", "", "", "", ""]);
        let f = t.frame().unwrap();
        assert!(!f.position.has_history() && !f.position.is_scrolled_up(), "{:?}", f.position);
        let c = f.cursor.unwrap();
        assert_eq!((c.col, c.row), (5, 0));
        // Lines are kept again from here.
        t.write("\r\nmore".repeat(5).as_bytes());
        assert!(t.frame().unwrap().position.has_history());
    }

    #[test]
    fn clearing_keeps_all_of_a_long_line() {
        let mut t = Term::new(10, 5, 100).unwrap();
        t.write(b"one\r\ntwo\r\n0123456789abcdefghijKLM\x1b[1A");
        t.clear_buffer().unwrap();
        assert_eq!(lines(&mut t), ["0123456789", "abcdefghij", "KLM", "", ""]);
        let c = t.frame().unwrap().cursor.unwrap();
        assert_eq!((c.col, c.row), (3, 1));
    }

    #[test]
    fn clearing_leaves_full_screen_programs_alone() {
        let mut t = Term::new(80, 5, 100).unwrap();
        t.write(b"\x1b[?1049h\x1b[Hpage\r\nof vim");
        t.clear_buffer().unwrap();
        assert!(t.frame().unwrap().full_screen);
        assert_eq!(lines(&mut t)[..2], ["page", "of vim"]);
    }

    #[test]
    fn clearing_waits_for_the_end_of_a_sequence() {
        let mut t = Term::new(80, 5, 100).unwrap();
        t.write("line\r\n".repeat(20).as_bytes());
        t.write(b"\x1b[1;3");
        t.clear_buffer().unwrap();
        t.write(b"");
        assert!(t.frame().unwrap().position.has_history());
        t.write(b"1mred");
        let f = t.frame().unwrap();
        assert!(!f.position.has_history());
        assert_eq!((f.rows[0][0].text.as_str(), f.rows[0][0].bold), ("red", true));
    }

    #[test]
    fn hostile_output_stays_bounded() {
        let mut t = Term::new(200, 50, 10_000).unwrap();
        // Every cell has its own colour and a pile of combining marks.
        let marks = "\u{301}".repeat(100);
        for n in 0..200_000u32 {
            t.write(format!("\x1b[38;2;{};{};{}me{marks}", n >> 16, (n >> 8) & 255, n & 255).as_bytes());
        }
        let used = t.terminal.memory_usage();
        eprintln!("hostile history: {used:?}");
        let f = t.frame().unwrap();
        assert!(f.rows.iter().flat_map(|r| r.iter()).all(|r| !r.cluster || r.text.len() <= MAX_CELL_BYTES));
    }

    #[test]
    fn history_estimate_matches_real_use() {
        for (cols, lines) in [(40, 10_000), (80, 1000), (80, 100_000), (120, 10_000), (200, 10_000), (300, 100_000)] {
            let mut t = Term::new(cols, 50, lines).unwrap();
            let chunk = "\x1b[1;32mgreen and \x1b[0;34mblue\x1b[0m\r\n".repeat(1000);
            for _ in 0..lines / 1000 + 4 {
                t.write(chunk.as_bytes());
            }
            let real = t.terminal.memory_usage().unwrap().primary.resident_bytes as f64;
            let guess = history_bytes(cols, lines) as f64;
            // Trimming goes by whole blocks, so a short history varies by one or two of them.
            assert!((guess - real).abs() < (real * 0.1).max(800_000.), "{cols} columns, {lines} lines: {guess} but really {real}");
        }
        assert_eq!(history_bytes(300, 1_000_000), MAX_HISTORY_BYTES);
        assert!(history_bytes(300, 0) < 1 << 20);
        let most = most_history_lines(300);
        assert!(history_bytes(300, most) < MAX_HISTORY_BYTES && history_bytes(300, most + 10) == MAX_HISTORY_BYTES);
    }

    #[test]
    fn flood() {
        let mut t = Term::new(200, 50, 10_000).unwrap();
        let chunk = "The quick brown fox jumps over the lazy dog.\r\n".repeat(1400);
        for _ in 0..(100_000_000 / chunk.len()) {
            t.write(chunk.as_bytes());
        }
        let total = t.total_rows().unwrap();
        assert!((10_000..=12_000).contains(&total), "{total} rows kept");
    }
}

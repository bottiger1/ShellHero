//! Terminal state on top of Ghostty's engine, turned into frames the window can draw.

use std::sync::Arc;

use anyhow::Result;
use libghostty_vt::{
    Terminal,
    effect::OnPtyWrite,
    render::{CellIterator, Dirty, RenderState, RowIterator},
    style::Underline,
    terminal::ScrollViewport,
};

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
pub struct Cursor {
    pub col: u16,
    pub row: u16,
    pub color: Rgb,
}

/// Everything needed to draw the terminal once. Cheap to clone.
#[derive(Clone, Debug)]
pub struct Frame {
    pub cols: u16,
    pub rows: Vec<Arc<Vec<Run>>>,
    pub cursor: Option<Cursor>,
    pub fg: Rgb,
    pub bg: Rgb,
}

/// Far more than 10,000 ordinary lines need.
const MAX_HISTORY_BYTES: usize = 256 << 20;
/// Longest text drawn in one cell. Real characters, joined emoji included, are shorter.
const MAX_CELL_BYTES: usize = 64;

struct Replies(Vec<u8>);

impl OnPtyWrite for Replies {
    fn on_pty_write(&mut self, _: &Terminal<'_>, data: &[u8]) {
        self.0.extend_from_slice(data);
    }
}

pub struct Term {
    terminal: Terminal<'static>,
    render: RenderState<'static>,
    rows: RowIterator<'static>,
    cells: CellIterator<'static>,
    cache: Vec<Arc<Vec<Run>>>,
    cols: u16,
}

impl Term {
    pub fn new(cols: u16, rows: u16, scrollback_lines: usize) -> Result<Self> {
        let mut terminal = Terminal::new(cols, rows)?;
        // History is trimmed in blocks of a few hundred lines, so keep some spare: the user
        // never gets fewer lines than they asked for.
        let spare = if scrollback_lines == 0 { 0 } else { 1000 };
        terminal.set_scrollback_max_lines(scrollback_lines.saturating_add(spare))?;
        // Ghostty also limits history by memory, by default to a few hundred lines. Allow
        // enough for the lines asked for, but never let a hostile server use it all.
        terminal.set_scrollback_max_bytes(MAX_HISTORY_BYTES)?;
        terminal
            .register_effects(Replies(Vec::new()))?
            .with_on_pty_write()?;
        Ok(Self {
            terminal,
            render: RenderState::new()?,
            rows: RowIterator::new()?,
            cells: CellIterator::new()?,
            cache: Vec::new(),
            cols,
        })
    }

    pub fn write(&mut self, data: &[u8]) {
        self.terminal.vt_write(data);
    }

    pub fn resize(&mut self, cols: u16, rows: u16, cell_w: u32, cell_h: u32) -> Result<()> {
        self.cols = cols;
        Ok(self.terminal.resize(cols, rows, cell_w, cell_h).map(|_| ())?)
    }

    /// Scrolls the view through history. Negative is up.
    pub fn scroll(&mut self, delta_rows: isize) -> Result<()> {
        Ok(self.terminal.scroll_viewport(ScrollViewport::Delta(delta_rows))?)
    }

    /// Bytes the terminal wants sent back to the program, such as cursor reports.
    pub fn take_replies(&mut self) -> Vec<u8> {
        self.terminal
            .effect_handler_mut::<Replies>()
            .map(|r| std::mem::take(&mut r.0))
            .unwrap_or_default()
    }

    /// Rows held, including scrollback.
    pub fn total_rows(&self) -> Result<usize> {
        Ok(self.terminal.total_rows()?)
    }

    /// Builds the current frame. Rows that did not change keep the same `Arc`.
    pub fn frame(&mut self) -> Result<Frame> {
        let snapshot = self.render.update(&self.terminal)?;
        let colors = snapshot.colors()?;
        let (def_fg, def_bg) = (Rgb::from(colors.foreground), Rgb::from(colors.background));
        let dirty = snapshot.dirty()?;
        let height = usize::from(snapshot.rows()?);
        let rebuild_all = dirty == Dirty::Full || self.cache.len() != height;
        self.cache.resize_with(height, Default::default);

        if rebuild_all || dirty != Dirty::Clean {
            let mut text = String::new();
            let mut rows = self.rows.update(&snapshot)?;
            let mut y = 0;
            while let Some(row) = rows.next() {
                if rebuild_all || row.dirty()? {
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

        let c = snapshot.cursor()?;
        let cursor = c.viewport.filter(|_| c.visible).map(|v| Cursor {
            col: v.x,
            row: v.y,
            color: colors.cursor.map_or(def_fg, Rgb::from),
        });
        Ok(Frame { cols: self.cols, rows: self.cache.clone(), cursor, fg: def_fg, bg: def_bg })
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

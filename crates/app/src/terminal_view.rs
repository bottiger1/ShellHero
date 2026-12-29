//! Draws terminal frames with GPUI.
//!
//! Each distinct character is shaped once and remembered, then painted straight to its
//! cell. Shaping whole lines again on every change would be too slow for busy output.

use std::collections::HashMap;

use gpui_kit::{
    App, BorderStyle, Bounds, Font, FontId, FontStyle, FontWeight, GlyphId, Hsla, Pixels, Point, Rgba,
    SharedString, Size, TextRun, Window, fill, font, outline, point, px, size,
};
use shellhero_core::term::{Frame, Rgb, Run, Shape};

#[derive(Clone, Copy)]
struct Glyph {
    font: FontId,
    id: GlyphId,
    x: Pixels,
    emoji: bool,
}

type Style = (bool, bool);

const MAX_REMEMBERED: usize = 8192;

pub struct Painter {
    family: SharedString,
    font_size: Pixels,
    pub cell: Size<Pixels>,
    baseline: Pixels,
    line: Pixels,
    scale: f32,
    chars: HashMap<(char, Style), Vec<Glyph>>,
    clusters: HashMap<(String, Style), Vec<Glyph>>,
}

pub fn hsla(c: Rgb) -> Hsla {
    Rgba {
        r: f32::from(c.0) / 255.,
        g: f32::from(c.1) / 255.,
        b: f32::from(c.2) / 255.,
        a: 1.,
    }
    .into()
}

impl Painter {
    pub fn new(family: impl Into<SharedString>, points: f32, window: &Window) -> Self {
        let family = family.into();
        // Windows font sizes are points; GPUI works in 96 dpi pixels.
        let font_size = px(points * 96. / 72.);
        let scale = window.scale_factor();
        let text = window.text_system();
        let id = text.resolve_font(&font(family.clone()));
        // Whole device pixels, so columns and box-drawing lines meet exactly.
        let snap = |v: f32| (v * scale).round().max(1.) / scale;
        let advance = text.ch_advance(id, font_size).unwrap_or(font_size * 0.55);
        let ascent = f32::from(text.ascent(id, font_size));
        let descent = f32::from(text.descent(id, font_size)).abs();
        Self {
            family,
            font_size,
            cell: size(px(snap(f32::from(advance))), px(snap(ascent + descent))),
            baseline: px(snap(ascent)),
            line: px(snap(1.)),
            scale,
            chars: HashMap::new(),
            clusters: HashMap::new(),
        }
    }

    /// Must be rebuilt when the window moves to a monitor with another scale.
    pub fn is_stale(&self, window: &Window) -> bool {
        self.scale != window.scale_factor()
    }

    pub fn grid(&self, area: Size<Pixels>) -> (u16, u16) {
        let n = |a: Pixels, c: Pixels| (f32::from(a) / f32::from(c) + 0.001).floor().max(1.) as u16;
        (n(area.width, self.cell.width), n(area.height, self.cell.height))
    }

    /// Cell size in device pixels.
    pub fn cell_px(&self) -> (u32, u32) {
        let n = |v: Pixels| (f32::from(v) * self.scale).round() as u32;
        (n(self.cell.width), n(self.cell.height))
    }

    fn shape(&self, text: &str, (bold, italic): Style, window: &Window) -> Vec<Glyph> {
        let font = Font {
            weight: if bold { FontWeight::BOLD } else { FontWeight::NORMAL },
            style: if italic { FontStyle::Italic } else { FontStyle::Normal },
            ..font(self.family.clone())
        };
        let run = TextRun {
            len: text.len(),
            font,
            color: Hsla::default(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let line = window
            .text_system()
            .shape_line(text.to_owned().into(), self.font_size, &[run], None);
        line.runs
            .iter()
            .flat_map(|r| {
                r.glyphs.iter().map(|g| Glyph {
                    font: r.font_id,
                    id: g.id,
                    x: g.position.x,
                    emoji: g.is_emoji,
                })
            })
            .collect()
    }

    /// `area` starts at the top left cell. `composing` is text an input method has not
    /// finished, shown at the cursor.
    pub fn paint(
        &mut self,
        frame: &Frame,
        area: Bounds<Pixels>,
        focused: bool,
        composing: Option<&str>,
        window: &mut Window,
        _: &mut App,
    ) {
        // The server chooses the characters, so do not remember them without end.
        if self.chars.len() > MAX_REMEMBERED {
            self.chars.clear();
        }
        if self.clusters.len() > MAX_REMEMBERED {
            self.clusters.clear();
        }
        let origin = area.origin;
        let cell = self.cell;
        let at = |col: u16, row: usize| -> Point<Pixels> {
            point(
                origin.x + cell.width * f32::from(col),
                origin.y + cell.height * row as f32,
            )
        };
        let block = |col: u16, row: usize, cells: u16| {
            Bounds::new(at(col, row), size(cell.width * f32::from(cells), cell.height))
        };

        // One layer each for backgrounds and text: nothing inside a layer overlaps, so
        // GPUI can skip working out what covers what.
        window.paint_layer(|window| {
            window.paint_quad(fill(area, hsla(frame.bg)));
        });
        window.paint_layer(|window| {
            for (y, row) in frame.rows.iter().enumerate() {
                for run in row.iter() {
                    if let Some(bg) = run.bg {
                        window.paint_quad(fill(block(run.col, y, run.cells), hsla(bg)));
                    }
                }
            }
        });
        window.paint_layer(|window| {
            if let Some(c) = frame.cursor {
                let cell = block(c.col, usize::from(c.row), 1);
                let line = self.line * 2.;
                let bar = |origin, size| fill(Bounds::new(origin, size), hsla(c.color));
                match c.shape {
                    Shape::Block if focused => window.paint_quad(fill(cell, hsla(c.color))),
                    // An empty box while typing goes elsewhere.
                    Shape::Block => window.paint_quad(outline(cell, hsla(c.color), BorderStyle::Solid)),
                    Shape::Bar => window.paint_quad(bar(cell.origin, size(line, cell.size.height))),
                    Shape::Underline => window.paint_quad(bar(
                        point(cell.origin.x, cell.bottom() - line),
                        size(cell.size.width, line),
                    )),
                }
            }
        });
        let under = frame.cursor.filter(|c| focused && c.shape == Shape::Block);
        window.paint_layer(|window| {
            for (y, row) in frame.rows.iter().enumerate() {
                let cursor = under.filter(|c| usize::from(c.row) == y).map(|c| c.col);
                for run in row.iter() {
                    self.paint_run(run, at(run.col, y), cursor, frame.bg, window);
                }
            }
        });
        if let (Some(text), Some(c)) = (composing, frame.cursor) {
            let glyphs = self.shape(text, (false, false), window);
            let from = at(c.col, usize::from(c.row));
            let width = glyphs.last().map_or(px(0.), |g| g.x + cell.width * 2.);
            window.paint_layer(|window| {
                window.paint_quad(fill(Bounds::new(from, size(width, cell.height)), hsla(frame.bg)));
                window.paint_quad(fill(
                    Bounds::new(point(from.x, from.y + cell.height - self.line), size(width, self.line)),
                    hsla(frame.fg),
                ));
            });
            window.paint_layer(|window| {
                draw(&glyphs, point(from.x, from.y + self.baseline), self.font_size, hsla(frame.fg), window);
            });
        }
    }

    fn paint_run(
        &mut self,
        run: &Run,
        origin: Point<Pixels>,
        cursor: Option<u16>,
        under_cursor: Rgb,
        window: &mut Window,
    ) {
        let style = (run.bold, run.italic);
        let color = hsla(run.fg);
        let ink = |col: u16| {
            if cursor == Some(col) { hsla(under_cursor) } else { color }
        };
        let baseline = origin.y + self.baseline;
        if run.cluster {
            let key = (run.text.clone(), style);
            if !self.clusters.contains_key(&key) {
                let glyphs = self.shape(&run.text, style, window);
                self.clusters.insert(key.clone(), glyphs);
            }
            draw(&self.clusters[&key], point(origin.x, baseline), self.font_size, ink(run.col), window);
        } else {
            for (i, ch) in run.text.chars().enumerate() {
                if ch == ' ' {
                    continue;
                }
                if !self.chars.contains_key(&(ch, style)) {
                    let glyphs = self.shape(ch.encode_utf8(&mut [0; 4]), style, window);
                    self.chars.insert((ch, style), glyphs);
                }
                let at = point(origin.x + self.cell.width * i as f32, baseline);
                draw(&self.chars[&(ch, style)], at, self.font_size, ink(run.col + i as u16), window);
            }
        }
        let width = self.cell.width * f32::from(run.cells);
        let mut rule = |y: Pixels| {
            window.paint_quad(fill(
                Bounds::new(point(origin.x, y), size(width, self.line)),
                color,
            ));
        };
        if run.underline {
            rule(baseline + self.line);
        }
        if run.strike {
            rule(origin.y + self.line * (f32::from(self.baseline) * 0.65 / f32::from(self.line)).round());
        }
    }
}

fn draw(glyphs: &[Glyph], at: Point<Pixels>, font_size: Pixels, color: Hsla, window: &mut Window) {
    for g in glyphs {
        let at = point(at.x + g.x, at.y);
        // A glyph that cannot be drawn is left blank rather than failing the frame.
        let _ = if g.emoji {
            window.paint_emoji(at, g.font, g.id, font_size)
        } else {
            window.paint_glyph(at, g.font, g.id, font_size, color)
        };
    }
}

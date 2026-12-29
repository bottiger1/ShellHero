//! Finding text in the terminal and its history.

use anyhow::Result;
use libghostty_vt::{
    Terminal,
    point::Space,
    search::{MatchBuffer, Search},
};

use super::Term;

/// "3 of 12". Match 1 is the newest.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Found {
    pub current: usize,
    pub total: usize,
}

pub(super) struct Find {
    search: Search<'static>,
    buffer: MatchBuffer,
}

impl Find {
    /// The columns to highlight in each visible row.
    pub(super) fn marks(&mut self, terminal: &Terminal<'_>, rows: u16) -> Result<Vec<Vec<(u16, u16)>>> {
        self.search.feed(terminal)?;
        let mut marks = vec![Vec::new(); usize::from(rows)];
        let last_col = terminal.cols()?.saturating_sub(1);
        for m in self.search.viewport_matches(terminal, &mut self.buffer)? {
            let at = |r| terminal.point_from_grid_ref(r, Space::Viewport).ok().flatten();
            let (Some(start), Some(end)) = (at(m.start()), at(m.end())) else {
                continue;
            };
            for y in start.y..=end.y.min(u32::from(rows).saturating_sub(1)) {
                let from = if y == start.y { start.x } else { 0 };
                let to = if y == end.y { end.x } else { last_col };
                marks[y as usize].push((from, to));
            }
        }
        Ok(marks)
    }
}

impl Term {
    /// Looks for `text` and shows the newest match. Letter case is ignored.
    pub fn find(&mut self, text: &str) -> Result<Found> {
        let mut find = match self.find.take() {
            Some(find) => find,
            None => Find { search: Search::new(&self.terminal)?, buffer: MatchBuffer::new() },
        };
        find.search.set_needle(&mut self.terminal, text.as_bytes())?;
        self.find = Some(find);
        self.terminal.set_selection(None)?;
        self.find_step(true)
    }

    /// Moves to the next older or newer match, wrapping around.
    pub fn find_step(&mut self, older: bool) -> Result<Found> {
        let Some(find) = &mut self.find else {
            return Ok(Found::default());
        };
        find.search.run(&self.terminal)?;
        let total = find.search.total_matches()?;
        let hit = if older {
            find.search.select_next(&self.terminal)?
        } else {
            find.search.select_prev(&self.terminal)?
        };
        let Some(hit) = hit else {
            return Ok(Found { current: 0, total });
        };
        self.terminal.set_selection(Some(hit.selection()?))?;
        Ok(Found { current: hit.index()? + 1, total })
    }

    pub fn find_end(&mut self) {
        self.find = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_in_history_and_wraps() {
        let mut t = Term::new(40, 5, 1000).unwrap();
        for i in 0..100 {
            t.write(format!("line {i} {}\r\n", if i % 40 == 3 { "Needle" } else { "hay" }).as_bytes());
        }
        assert_eq!(t.find("needle").unwrap(), Found { current: 1, total: 3 });
        let text = |t: &mut Term| {
            t.frame().unwrap().rows.iter().map(|r| r.iter().map(|r| r.text.clone()).collect::<String>()).collect::<Vec<_>>()
        };
        assert!(text(&mut t).iter().any(|l| l.contains("line 83 Needle")));
        assert_eq!(t.find_step(true).unwrap().current, 2);
        assert!(text(&mut t).iter().any(|l| l.contains("line 43 Needle")));
        assert_eq!(t.find_step(false).unwrap().current, 1);
        assert_eq!(t.find_step(false).unwrap().current, 3);
        assert_eq!(t.selected_text().as_deref(), Some("Needle"));
    }

    #[test]
    fn counts_again_after_clearing() {
        let mut t = Term::new(40, 5, 1000).unwrap();
        t.write(("needle\r\n".repeat(20) + "needle").as_bytes());
        assert_eq!(t.find("needle").unwrap(), Found { current: 1, total: 21 });
        t.find_step(true).unwrap();
        t.clear_buffer().unwrap();
        assert_eq!(t.find("needle").unwrap(), Found { current: 1, total: 1 });
    }

    #[test]
    fn highlights_matches_until_closed() {
        let mut t = Term::new(40, 5, 100).unwrap();
        t.write(b"foo bar foo");
        t.find("foo").unwrap();
        let f = t.frame().unwrap();
        let marked: Vec<_> = f.rows[0].iter().filter(|r| r.bg.is_some()).map(|r| r.col).collect();
        assert_eq!(marked, [0, 8]);
        assert_ne!(f.rows[0][0].bg, f.rows[0].last().unwrap().bg);
        t.find_end();
        t.clear_selection().unwrap();
        assert!(t.frame().unwrap().rows[0].iter().all(|r| r.bg.is_none()));
    }

    #[test]
    fn nothing_found() {
        let mut t = Term::new(40, 5, 100).unwrap();
        t.write(b"abc");
        assert_eq!(t.find("zzz").unwrap(), Found::default());
        assert_eq!(t.find("").unwrap(), Found::default());
    }
}

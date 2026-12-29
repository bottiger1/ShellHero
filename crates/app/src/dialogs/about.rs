//! What this program is and whose work it uses.

use std::rc::Rc;

use gpui_kit::{
    App, Render, SharedString, UniformListScrollHandle, Window,
    component::{ActiveTheme as _, WindowExt as _, scroll::ScrollableElement as _},
    div, prelude::*, px, uniform_list,
};
use shellhero_core::{APP_NAME, store::Store};

use super::{column, heading, hint};

/// Written by scripts/build.ps1.
const LICENSES: &str = include_str!("../../assets/licenses.txt");
const WIDTH: usize = 104;

struct About {
    lines: Rc<Vec<SharedString>>,
    scroll: UniformListScrollHandle,
}

pub fn open(window: &mut Window, cx: &mut App) {
    let view = cx.new(|_| About { lines: Rc::new(wrap(LICENSES)), scroll: UniformListScrollHandle::new() });
    super::show(format!("About {APP_NAME}"), 860., view, |_, window, cx| window.close_dialog(cx), window, cx);
}

/// Lines short enough for the list, whose rows are all one line high.
fn wrap(text: &str) -> Vec<SharedString> {
    let mut lines = Vec::new();
    for line in text.lines() {
        let line = line.replace('\t', "    ").replace(char::is_control, "");
        let mut rest = line.trim_end();
        while let Some((limit, _)) = rest.char_indices().nth(WIDTH) {
            let cut = rest[..limit].rfind(' ').filter(|i| !rest[..*i].trim().is_empty()).unwrap_or(limit);
            lines.push(rest[..cut].to_owned().into());
            rest = rest[cut..].trim_start();
        }
        lines.push(rest.to_owned().into());
    }
    lines
}

impl Render for About {
    fn render(&mut self, window: &mut Window, cx: &mut gpui_kit::Context<Self>) -> impl IntoElement {
        let lines = self.lines.clone();
        let list = uniform_list("licenses", lines.len(), move |range, _, _| {
            range.map(|i| div().h(px(17.)).whitespace_nowrap().child(lines[i].clone())).collect()
        })
        .track_scroll(&self.scroll)
        .size_full();
        // What is left under the title and the lines above the list.
        let height = (window.viewport_size().height - px(330.)).clamp(px(80.), px(420.));
        column()
            .child(div().child(format!("{APP_NAME} {}", env!("CARGO_PKG_VERSION"))))
            .child(hint("A simple tabbed SSH client. The terminal is Ghostty's.", cx))
            .child(hint(
                format!("Servers and settings are kept in {}.", Store::default_dir().join("ShellHero.json").display()),
                cx,
            ))
            .child(heading("Licences of the libraries it uses"))
            .child(
                div()
                    .relative()
                    .h(height)
                    .p_2()
                    .rounded_md()
                    .border_1()
                    .border_color(cx.theme().border)
                    .font_family("Consolas")
                    .text_xs()
                    .child(list)
                    .vertical_scrollbar(&self.scroll),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn licences_are_included_and_fit() {
        let lines = wrap(LICENSES);
        assert!(lines.iter().all(|l| l.chars().count() <= WIDTH));
        for name in ["Ghostty", "russh", "gpui"] {
            assert!(lines.iter().any(|l| l.contains(name)), "{name}");
        }
        assert_eq!(wrap("  a\tb\n\nc"), ["  a    b", "", "c"]);
        let long = format!("{} end", "x".repeat(WIDTH));
        assert_eq!(wrap(&long), ["x".repeat(WIDTH), "end".to_string()]);
        // No text is lost.
        let words = |s: &str| s.split_whitespace().collect::<String>();
        let joined: String = lines.iter().map(|l| words(l)).collect();
        assert_eq!(joined, words(&LICENSES.replace(|c: char| c.is_control() && !c.is_whitespace(), "")));
    }
}

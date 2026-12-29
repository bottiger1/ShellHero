//! What is known about files on a server, with their permissions to change.

use gpui_kit::{
    App, Context, Div, Entity, Render, SharedString, Subscription, Task, Window,
    component::{
        Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        input::{Input, InputEvent, InputState},
    },
    div, prelude::*, px,
};
use shellhero_core::ssh::sftp::{self, About, Ask, Change, Entry, Fact, Inside, Kind, RemotePath, Scope};
use tokio::sync::mpsc::unbounded_channel;

use super::{buttons, cancel, choices, column, heading, problem, row, sheet, text, value};
use crate::{
    file_list::extension,
    files::{FilesView, size},
    platform::local_time,
};

const SCOPES: [Scope; 4] = [Scope::Chosen, Scope::All, Scope::Files, Scope::Folders];

/// Permissions as far as they are the same for everything: which bits those are, and the bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Bits {
    known: u32,
    on: u32,
}

impl Bits {
    /// Nothing when there are none to show.
    fn of(modes: impl IntoIterator<Item = u32>) -> Option<Self> {
        let modes: Vec<_> = modes.into_iter().map(|m| m & 0o7777).collect();
        let first = *modes.first()?;
        let differ = modes.iter().fold(0, |differ, m| differ | (m ^ first));
        // Setuid and the like only count where there are some.
        let shown = if modes.iter().any(|m| m & 0o7000 != 0) { 0o7777 } else { 0o777 };
        let known = shown & !differ;
        Some(Self { known, on: first & known })
    }

    /// Three digits leave setuid and the like as they are. Four set them.
    fn read(text: &str) -> Option<Self> {
        let known = match text.len() {
            3 => 0o777,
            4 => 0o7777,
            _ => return None,
        };
        let digits = text.bytes().all(|b| (b'0'..=b'7').contains(&b));
        digits.then(|| u32::from_str_radix(text, 8).ok()).flatten().map(|on| Self { known, on })
    }

    fn text(self) -> String {
        match self.known {
            0o777 => format!("{:03o}", self.on),
            0o7777 => format!("{:04o}", self.on),
            _ => String::new(),
        }
    }
}

struct Properties {
    files: Entity<FilesView>,
    entries: Vec<Entry>,
    about: Option<About>,
    inside: Option<Inside>,
    /// Links have no permissions of their own, and some servers do not tell.
    old: Option<Bits>,
    new: Option<Bits>,
    digits: Entity<InputState>,
    scope: usize,
    run_files: bool,
    /// Why not everything could be found out.
    problem: Option<String>,
    error: Option<String>,
    _typed: Subscription,
    _receive: Task<()>,
}

pub fn open(files: Entity<FilesView>, entries: Vec<Entry>, window: &mut Window, cx: &mut App) {
    let folders: Vec<_> = entries.iter().filter(|e| is_folder(e)).map(|e| e.path.clone()).collect();
    let path = if let [one] = &entries[..] { Some(one.path.clone()) } else { None };
    let (tell, mut told) = unbounded_channel();
    let asked = files.read(cx).ready();
    files.read(cx).ask(Ask::Properties { path, folders, tell });
    let old = Bits::of(entries.iter().filter(|e| !e.link).filter_map(|e| e.mode));
    let digits = text(&old.map(Bits::text).unwrap_or_default(), "", window, cx);
    let view = cx.new(|cx| Properties {
        files,
        entries,
        about: None,
        inside: None,
        old,
        new: old,
        scope: 0,
        run_files: false,
        problem: (!asked).then(|| "There is no connection.".into()),
        error: None,
        _typed: cx.subscribe(&digits, |this: &mut Properties, digits, e: &InputEvent, cx| {
            if let (InputEvent::Change, Some(bits)) = (e, Bits::read(&value(&digits, cx))) {
                this.new = Some(bits);
                cx.notify();
            }
        }),
        digits,
        _receive: cx.spawn_in(window, async move |this, cx| {
            while let Some(fact) = told.recv().await {
                if this.update_in(cx, |this, window, cx| this.learn(fact, window, cx)).is_err() {
                    return;
                }
            }
            let _ = this.update(cx, |this, cx| this.told_all(cx));
        }),
    });
    super::show("Properties", 640., view, Properties::apply, window, cx);
}

fn is_folder(e: &Entry) -> bool {
    e.kind == Kind::Folder && !e.link
}

/// Such as "1,234,567".
fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut text = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            text.push(',');
        }
        text.push(c);
    }
    text
}

fn exact(bytes: u64) -> String {
    if bytes < 1024 { size(bytes) } else { format!("{} ({} bytes)", size(bytes), thousands(bytes)) }
}

fn count(files: u64, folders: u64) -> String {
    let some = |n: u64, one: &str| format!("{} {one}{}", thousands(n), if n == 1 { "" } else { "s" });
    format!("{}, {}", some(files, "file"), some(folders, "folder"))
}

impl Properties {
    fn learn(&mut self, fact: Fact, window: &mut Window, cx: &mut Context<Self>) {
        match fact {
            Fact::About(about) => {
                // The list may be older. What the user changed already stays.
                let now = Bits::of(about.mode.filter(|_| about.target.is_none() && self.old.is_some()));
                if now.is_some() && now != self.old && self.new == self.old {
                    (self.old, self.new) = (now, now);
                    self.show_digits(window, cx);
                }
                self.about = Some(about);
            }
            Fact::Inside(inside) => self.inside = Some(inside),
            Fact::Failed(why) => self.problem = Some(why),
        }
        cx.notify();
    }

    /// Nothing more comes, also when the connection was lost.
    fn told_all(&mut self, cx: &mut Context<Self>) {
        let waiting = (self.entries.len() == 1 && self.about.is_none())
            || (self.entries.iter().any(is_folder) && self.inside.is_none_or(|i| !i.done));
        if waiting && self.problem.is_none() {
            self.problem = Some("The connection was lost.".into());
        }
        cx.notify();
    }

    fn show_digits(&self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.new.map(Bits::text).unwrap_or_default();
        self.digits.update(cx, |digits, cx| digits.set_value(text, window, cx));
    }

    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(bits) = self.new else { return window.close_dialog(cx) };
        let typed = value(&self.digits, cx);
        if !typed.is_empty() && Bits::read(&typed).is_none() {
            self.error = Some("Type three or four digits from 0 to 7.".into());
            return cx.notify();
        }
        let scope = SCOPES[self.scope];
        if scope == Scope::Chosen && self.new == self.old {
            return window.close_dialog(cx);
        }
        if !self.files.read(cx).ready() {
            self.error = Some("There is no connection.".into());
            return cx.notify();
        }
        let paths: Vec<RemotePath> = self.entries.iter().filter(|e| !e.link).map(|e| e.path.clone()).collect();
        let change = Change { mask: bits.known, bits: bits.on, scope, run_files: self.run_files };
        let ask = {
            let (files, paths) = (self.files.clone(), paths.clone());
            move |cx: &mut App| {
                files.read(cx).ask(Ask::Permissions { paths: paths.clone(), change });
            }
        };
        if scope == Scope::Chosen {
            ask(cx);
            return window.close_dialog(cx);
        }
        let what = match &self.entries[..] {
            [one] => one.name.clone(),
            _ => "these folders".into(),
        };
        let title = match scope {
            Scope::Files => format!("Change the permissions of all files in {what}?"),
            Scope::Folders => format!("Change the permissions of {what} and all folders inside?"),
            _ => format!("Change the permissions of {what} and everything inside?"),
        };
        super::confirm(title, "This cannot be undone.", "Change", window, cx, move |window, cx| {
            ask(cx);
            // The question closes by itself, and this window with it.
            window.close_dialog(cx);
        });
    }

    fn render_facts(&self) -> Div {
        let fact = |label: &'static str, text: String| row(label, div().pt_0p5().text_sm().child(text));
        let time = |time: Option<u32>| time.and_then(local_time);
        let links = self.entries.iter().filter(|e| e.link).count() as u64;
        let folders = self.entries.iter().filter(|e| is_folder(e)).count() as u64;
        let files = self.entries.len() as u64 - folders;
        let parent = sftp::shown(sftp::parent(&self.entries[0].path).as_bytes());
        let inside = self.inside.unwrap_or_default();
        let going = folders > 0 && !inside.done && self.problem.is_none();
        let more = if going { "..." } else { "" };
        let unread = match inside.unread {
            0 => String::new(),
            1 => ", 1 folder could not be read".into(),
            n => format!(", {} folders could not be read", thousands(n)),
        };
        let [one] = &self.entries[..] else {
            let bytes = self.entries.iter().filter(|e| e.kind == Kind::File && !e.link).map(|e| e.size).sum::<u64>();
            return column()
                .gap_1()
                .child(fact("Selected", count(files, folders)))
                .child(fact("Location", parent))
                .child(fact("Size", exact(bytes + inside.bytes) + more))
                .when(folders > 0, |facts| facts.child(fact("Contains", count(inside.files, inside.folders) + &unread + more)));
        };
        let about = self.about.clone().unwrap_or_default();
        let kind = match (one.kind, extension(one)) {
            _ if links > 0 && one.broken => "Broken link".into(),
            (Kind::Folder, _) if one.link => "Link to a folder".into(),
            (Kind::File, _) if one.link => "Link to a file".into(),
            _ if one.link => "Link".into(),
            (Kind::Folder, _) => "Folder".into(),
            (Kind::File, "") => "File".into(),
            (Kind::File, extension) => format!("File (.{extension})"),
            (Kind::Other, _) => "Device".into(),
        };
        let bytes = if one.link { one.size } else { self.about.as_ref().map_or(one.size, |a| a.size) };
        column()
            .gap_1()
            .child(fact("Name", one.name.clone()))
            .child(fact("Location", parent))
            .child(fact("Type", kind))
            .children(about.target.map(|to| fact("Leads to", sftp::shown(to.as_bytes()))))
            .when(one.kind == Kind::File, |facts| facts.child(fact("Size", exact(bytes))))
            .when(folders > 0, |facts| {
                facts
                    .child(fact("Size", exact(inside.bytes) + more))
                    .child(fact("Contains", count(inside.files, inside.folders) + &unread + more))
            })
            .when(!one.owner.is_empty(), |facts| facts.child(fact("Owner", one.owner.clone())))
            .children(time(about.modified.or(one.modified)).map(|t| fact("Modified", t)))
            .children(time(about.accessed).map(|t| fact("Accessed", t)))
            .children(time(one.created).map(|t| fact("Created", t)))
    }

    fn render_permissions(&self, bits: Bits, cx: &mut Context<Self>) -> Div {
        let who = [("Owner", 6), ("Group", 3), ("Others", 0)];
        let grid = who.into_iter().map(|(name, shift)| {
            let boxes = [("Read", 4), ("Write", 2), ("Execute", 1)].into_iter().map(|(label, bit)| {
                let bit = bit << shift;
                let label: SharedString = if bits.known & bit == 0 { format!("{label} (mixed)").into() } else { label.into() };
                let tick = Checkbox::new(("permission", bit as usize)).label(label).checked(bits.on & bit != 0);
                div().w(px(135.)).flex_none().child(tick.on_click(cx.listener(move |this, on: &bool, window, cx| {
                    if let Some(bits) = &mut this.new {
                        bits.known |= bit;
                        bits.on = if *on { bits.on | bit } else { bits.on & !bit };
                    }
                    this.error = None;
                    this.show_digits(window, cx);
                    cx.notify();
                })))
            });
            row(name, div().flex().flex_wrap().pt_0p5().children(boxes))
        });
        let this = cx.entity();
        let pick = move |f: fn(&mut Self, usize)| {
            let this = this.clone();
            move |i: usize, _: &mut Window, cx: &mut App| {
                this.update(cx, |this, cx| {
                    f(this, i);
                    cx.notify();
                });
            }
        };
        let one = if self.entries.len() == 1 { "This folder" } else { "Selected" };
        column()
            .child(heading("Permissions"))
            .child(column().gap_1().children(grid))
            .child(row("Number", div().w(px(80.)).child(Input::new(&self.digits).small())))
            .when(self.entries.iter().any(is_folder), |form| {
                let labels = [one, "Everything inside too", "Only files", "Only folders"];
                form.child(row("Apply to", choices("scope", &labels, self.scope, pick(|this, i| this.scope = i)))).when(
                    SCOPES[self.scope] == Scope::All,
                    |form| {
                        let labels = ["Keep as it is", "Change too"];
                        form.child(row(
                            "Execute on files",
                            choices("run", &labels, self.run_files as usize, pick(|this, i| this.run_files = i == 1)),
                        ))
                    },
                )
            })
    }
}

impl Render for Properties {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let form = column().child(self.render_facts()).children(self.problem.clone().map(|why| problem(why, cx)));
        let form = match self.new {
            Some(bits) => form.child(self.render_permissions(bits, cx)),
            None => form,
        };
        let footer = match self.new {
            Some(_) => buttons()
                .child(cancel())
                .child(Button::new("apply").primary().label("Apply").on_click(cx.listener(|this, _, window, cx| this.apply(window, cx)))),
            None => buttons().child(Button::new("close").label("Close").on_click(|_, window, cx| window.close_dialog(cx))),
        };
        sheet(form, column().children(self.error.clone().map(|e| problem(e, cx))).child(footer), window)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permissions_are_read_and_mixed() {
        assert_eq!(Bits::read("755"), Some(Bits { known: 0o777, on: 0o755 }));
        assert_eq!(Bits::read("1777"), Some(Bits { known: 0o7777, on: 0o1777 }));
        assert_eq!(["", "75", "758", "+75", "07555"].map(Bits::read), [None; 5]);
        assert_eq!(Bits::of([0o100644]).unwrap().text(), "644");
        assert_eq!(Bits::of([0o4755]).unwrap().text(), "4755");
        // What differs is not known, so it stays as it is for each.
        let mixed = Bits::of([0o644, 0o755]).unwrap();
        assert_eq!((mixed, mixed.text()), (Bits { known: 0o666, on: 0o644 }, String::new()));
        assert_eq!(Bits::of([]), None);
    }

    #[test]
    fn numbers_are_easy_to_read() {
        assert_eq!([0, 999, 1000, 1234567].map(thousands), ["0", "999", "1,000", "1,234,567"]);
        assert_eq!([exact(5), exact(2048)], ["5 bytes", "2.0 KB (2,048 bytes)"]);
        assert_eq!(count(1, 1200), "1 file, 1,200 folders");
    }
}

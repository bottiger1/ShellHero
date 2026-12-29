//! Folders to come back to, on one server or on all of them.

use gpui_kit::{
    App, Context, Div, Entity, Focusable as _, Render, SharedString, Window,
    assets::IconName as Lucide,
    component::{
        ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputState},
    },
    div, prelude::*, px, relative,
};
use shellhero_core::{
    ssh::sftp::{self, RemotePath},
    store::Store,
};

use super::{buttons, column, heading, hint, line, problem};
use crate::{files::FilesView, icons::{Art, ArtButton as _}, shared::Shared};

struct Bookmarks {
    files: Entity<FilesView>,
    /// The saved server. An address that is not saved has no list of its own.
    server: String,
    editing: Option<(Dragged, Entity<InputState>)>,
    error: Option<String>,
}

/// A bookmark, and which list it is in.
#[derive(Clone, PartialEq)]
struct Dragged {
    everywhere: bool,
    path: String,
}

impl Render for Dragged {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().popover)
            .text_color(cx.theme().popover_foreground)
            .text_sm()
            .child(sftp::shown(self.path.as_bytes()))
    }
}

pub fn open(files: Entity<FilesView>, server: String, window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| {
        cx.observe(&files, |_, _, cx| cx.notify()).detach();
        Bookmarks { files, server, editing: None, error: None }
    });
    super::show("Bookmarks", 600., view, Bookmarks::enter, window, cx);
}

/// The bookmarks of a server, or with `None` those for all servers.
fn list<'a>(store: &'a mut Store, server: Option<&str>) -> Option<&'a mut Vec<String>> {
    match server {
        Some(id) => store.servers.iter_mut().find(|s| s.id == id).map(|s| &mut s.bookmarks),
        None => Some(&mut store.settings.bookmarks),
    }
}

fn add(all: &mut Vec<String>, path: String) {
    if !all.contains(&path) {
        all.push(path);
    }
}

/// Moves a bookmark to a place in a list, which can be the other one.
fn place(store: &mut Store, server: &str, bookmark: &Dragged, everywhere: bool, mut at: usize) {
    let side = |everywhere: bool| (!everywhere).then_some(server);
    let Some(to) = list(store, side(everywhere)) else { return };
    if let Some(old) = to.iter().position(|b| *b == bookmark.path) {
        to.remove(old);
        at -= usize::from(old < at);
    }
    to.insert(at.min(to.len()), bookmark.path.clone());
    if everywhere != bookmark.everywhere
        && let Some(from) = list(store, side(bookmark.everywhere))
    {
        from.retain(|b| *b != bookmark.path);
    }
}

fn change_path(all: &mut [String], old: &str, new: &str) -> Result<(), String> {
    if new.is_empty() {
        return Err("Type a path.".into());
    }
    if new != old && all.iter().any(|b| b == new) {
        return Err(format!("{new} is in the list already."));
    }
    all.iter_mut().filter(|b| *b == old).for_each(|b| *b = new.to_owned());
    Ok(())
}

impl Bookmarks {
    fn change(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Store) -> Result<(), String>) -> bool {
        let mut result = Ok(());
        let saved = Shared::change(cx, |store| result = f(store));
        self.error = result.and(saved).err();
        cx.notify();
        self.error.is_none()
    }

    fn change_list(&mut self, everywhere: bool, cx: &mut Context<Self>, f: impl FnOnce(&mut Vec<String>)) {
        let server = (!everywhere).then(|| self.server.clone());
        self.change(cx, |store| {
            list(store, server.as_deref()).map(f);
            Ok(())
        });
    }

    fn edit(&mut self, bookmark: Dragged, window: &mut Window, cx: &mut Context<Self>) {
        let input = super::text(&bookmark.path, "Folder", window, cx);
        let focus = input.focus_handle(cx);
        // After this click, which would take the focus.
        window.defer(cx, move |window, cx| focus.focus(window, cx));
        (self.editing, self.error) = (Some((bookmark, input)), None);
        cx.notify();
    }

    fn enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((bookmark, input)) = self.editing.clone() else { return window.close_dialog(cx) };
        let (new, server) = (super::value(&input, cx), (!bookmark.everywhere).then(|| self.server.clone()));
        if self.change(cx, |store| match list(store, server.as_deref()) {
            Some(all) => change_path(all, &bookmark.path, &new),
            None => Ok(()),
        }) {
            self.editing = None;
        }
    }

    fn section(&self, everywhere: bool, all: &[String], here: Option<&str>, ready: bool, cx: &mut Context<Self>) -> Div {
        let (title, id) = if everywhere { ("All servers", "all") } else { ("This server", "this") };
        let marked = here.is_some_and(|h| all.iter().any(|b| b == h));
        let new = here.map(str::to_owned);
        let button = Button::new((id, 0usize)).small().outline().art_label(Art::New, "Add", !marked && new.is_some());
        let head = line().child(heading(title).flex_1()).child(button.disabled(marked || new.is_none()).on_click(
            cx.listener(move |this, _, _, cx| {
                if let Some(new) = new.clone() {
                    this.change_list(everywhere, cx, |all| add(all, new));
                }
            }),
        ));
        let rows: Vec<_> = all.iter().enumerate().map(|(i, path)| self.row((id, i), everywhere, path, here, ready, cx)).collect();
        let none = all.is_empty().then(|| div().relative().child(hint("None", cx)).child(self.gap(everywhere, 0, 0., 1., cx)));
        div().flex().flex_col().gap_1().child(head).children(none).children(rows)
    }

    fn row(
        &self,
        (id, i): (&'static str, usize),
        everywhere: bool,
        path: &str,
        here: Option<&str>,
        ready: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let bookmark = Dragged { everywhere, path: path.to_owned() };
        let button = |n: usize| Button::new((id, 3 * i + n)).ghost().small();
        if let Some((_, input)) = self.editing.as_ref().filter(|(b, _)| *b == bookmark) {
            return line()
                .child(div().flex_1().min_w_0().child(Input::new(input).small()))
                .child(button(1).art(Art::Done.draw(), true).tooltip("Save").on_click(
                    cx.listener(|this, _, window, cx| this.enter(window, cx)),
                ))
                .child(button(2).icon(IconName::Close).tooltip("Cancel").on_click(cx.listener(|this, _, _, cx| {
                    (this.editing, this.error) = (None, None);
                    cx.notify();
                })));
        }
        let (to, gone, changed) = (path.to_owned(), path.to_owned(), bookmark.clone());
        let theme = cx.theme();
        let (hover, active) = (theme.list_hover, theme.primary.opacity(0.22));
        let name = line()
            .id(SharedString::from(format!("{id}-{path}")))
            .relative()
            .flex_1()
            .min_w_0()
            .h(px(28.))
            .px_2()
            .rounded_md()
            .text_sm()
            .cursor_pointer()
            .when(here == Some(path), |row| row.bg(active))
            .when(here != Some(path), |row| row.hover(move |s| s.bg(hover)))
            .child(Icon::new(Lucide::GripVertical).xsmall().flex_none().text_color(theme.muted_foreground))
            .child(div().flex_1().min_w_0().truncate().line_height(relative(1.4)).child(sftp::shown(path.as_bytes())))
            .on_drag(bookmark, |dragged, _, _, cx| {
                let dragged = dragged.clone();
                cx.new(|_| dragged)
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                if ready {
                    window.close_dialog(cx);
                    this.files.update(cx, |files, cx| files.go(RemotePath::from(to.as_str()), cx));
                }
            }))
            .child(self.gap(everywhere, i, 0., 0.5, cx))
            .child(self.gap(everywhere, i + 1, 0.5, 0.5, cx));
        line()
            .child(name)
            .child(button(1).art(Art::Edit.draw(), true).tooltip("Edit").on_click(
                cx.listener(move |this, _, window, cx| this.edit(changed.clone(), window, cx)),
            ))
            .child(button(2).art(Art::Delete.draw(), true).tooltip("Remove").on_click(
                cx.listener(move |this, _, _, cx| this.change_list(everywhere, cx, |all| all.retain(|b| *b != gone))),
            ))
    }

    /// Where a dragged bookmark can be dropped: before the one with this number.
    fn gap(&self, everywhere: bool, at: usize, top: f32, height: f32, cx: &mut Context<Self>) -> Div {
        let color = cx.theme().primary;
        div()
            .absolute()
            .left_0()
            .right_0()
            .top(relative(top))
            .h(relative(height))
            .drag_over::<Dragged>(move |style, _, _, _| {
                let style = style.border_color(color);
                if top == 0. { style.border_t_2() } else { style.border_b_2() }
            })
            .on_drop(cx.listener(move |this, dragged: &Dragged, _, cx| {
                let server = this.server.clone();
                this.change(cx, |store| {
                    place(store, &server, dragged, everywhere, at);
                    Ok(())
                });
            }))
    }
}

impl Render for Bookmarks {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let files = self.files.read(cx);
        let (here, ready) = (files.here(), files.ready());
        let store = &Shared::get(cx).store;
        let own = store.server(&self.server).map(|s| s.bookmarks.clone());
        let shared = store.settings.bookmarks.clone();
        let form = column()
            .children(own.map(|own| self.section(false, &own, here.as_deref(), ready, cx)))
            .child(self.section(true, &shared, here.as_deref(), ready, cx));
        let footer = column()
            .children(self.error.clone().map(|e| problem(e, cx)))
            .child(buttons().child(Button::new("close").label("Close").on_click(|_, window, cx| window.close_dialog(cx))));
        super::sheet(form, footer, window)
    }
}

#[cfg(test)]
mod tests {
    use shellhero_core::store::Server;

    use super::*;

    #[test]
    fn a_server_and_all_servers_have_their_own() {
        let folder = std::env::temp_dir().join(format!("shellhero-bookmarks-{}", shellhero_core::store::new_id()));
        let mut store = Store::open(&folder).unwrap();
        store.servers = vec![Server { id: "a".into(), ..Default::default() }, Server { id: "b".into(), ..Default::default() }];
        add(list(&mut store, Some("a")).unwrap(), "/srv".into());
        for path in ["/var/log", "/Etc", "/var/log"] {
            add(list(&mut store, None).unwrap(), path.into());
        }
        store.save().unwrap();
        let mut store = Store::open(&folder).unwrap();
        assert_eq!(*list(&mut store, Some("a")).unwrap(), ["/srv"]);
        assert!(list(&mut store, Some("b")).unwrap().is_empty());
        assert_eq!(*list(&mut store, None).unwrap(), ["/var/log", "/Etc"]);
        assert!(list(&mut store, Some("not saved")).is_none());
        let dragged = |everywhere, path: &str| Dragged { everywhere, path: path.into() };
        place(&mut store, "a", &dragged(true, "/var/log"), true, 2);
        assert_eq!(*list(&mut store, None).unwrap(), ["/Etc", "/var/log"]);
        place(&mut store, "a", &dragged(true, "/var/log"), true, 0);
        assert_eq!(*list(&mut store, None).unwrap(), ["/var/log", "/Etc"]);
        place(&mut store, "a", &dragged(true, "/Etc"), false, 0);
        assert_eq!(*list(&mut store, Some("a")).unwrap(), ["/Etc", "/srv"]);
        let own = list(&mut store, Some("a")).unwrap();
        assert!(change_path(own, "/Etc", "/srv").is_err() && change_path(own, "/Etc", "").is_err());
        change_path(own, "/Etc", "/etc").unwrap();
        assert_eq!(*own, ["/etc", "/srv"]);
        assert_eq!(*list(&mut store, None).unwrap(), ["/var/log"]);
        std::fs::remove_dir_all(folder).unwrap();
    }
}

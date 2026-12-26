//! Folders to come back to, on one server or on all of them.

use gpui_kit::{
    App, Context, Div, Entity, Render, Window,
    assets::IconName as Lucide,
    component::{
        Disableable as _, Selectable as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
    },
    div, prelude::*, relative,
};
use sshtabs_core::{
    ssh::sftp::{self, RemotePath},
    store::Store,
};

use super::{buttons, column, heading, hint, line, problem};
use crate::{files::FilesView, shared::Shared};

struct Bookmarks {
    files: Entity<FilesView>,
    /// The saved server. An address that is not saved has no list of its own.
    server: String,
    error: Option<String>,
}

pub fn open(files: Entity<FilesView>, server: String, window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| {
        cx.observe(&files, |_, _, cx| cx.notify()).detach();
        Bookmarks { files, server, error: None }
    });
    super::show("Bookmarks", 600., view, |_, window, cx| window.close_dialog(cx), window, cx);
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
        all.sort_by_cached_key(|b| b.to_lowercase());
    }
}

impl Bookmarks {
    fn change(&mut self, everywhere: bool, cx: &mut Context<Self>, f: impl FnOnce(&mut Vec<String>)) {
        let server = (!everywhere).then_some(self.server.as_str());
        let saved = Shared::change(cx, |store| {
            if let Some(all) = list(store, server) {
                f(all);
            }
        });
        self.error = saved.err();
        // Its button shows whether the folder has a bookmark.
        self.files.update(cx, |_, cx| cx.notify());
        cx.notify();
    }

    fn section(&self, everywhere: bool, all: &[String], here: Option<&str>, ready: bool, cx: &mut Context<Self>) -> Div {
        let (title, id) = if everywhere { ("All servers", "all") } else { ("This server", "this") };
        let marked = here.is_some_and(|h| all.iter().any(|b| b == h));
        let new = here.map(str::to_owned);
        let button = Button::new((id, 0usize)).small().outline().icon(Lucide::Plus).label("Add this folder");
        let head = line().child(heading(title).flex_1()).child(button.disabled(marked || new.is_none()).on_click(
            cx.listener(move |this, _, _, cx| {
                if let Some(new) = new.clone() {
                    this.change(everywhere, cx, |all| add(all, new));
                }
            }),
        ));
        let rows = all.iter().enumerate().map(|(i, path)| {
            let (to, gone) = (path.clone(), path.clone());
            line()
                .child(
                    div().flex_1().min_w_0().child(
                        Button::new((id, 2 * i + 1))
                            .ghost()
                            .small()
                            .w_full()
                            .child(div().flex_1().min_w_0().truncate().line_height(relative(1.4)).text_left().child(sftp::shown(path.as_bytes())))
                            .selected(here == Some(path.as_str()))
                            .disabled(!ready)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                window.close_dialog(cx);
                                this.files.update(cx, |files, cx| files.go(RemotePath::from(to.as_str()), cx));
                            })),
                    ),
                )
                .child(Button::new((id, 2 * i + 2)).ghost().small().icon(Lucide::Trash).tooltip("Remove").on_click(
                    cx.listener(move |this, _, _, cx| this.change(everywhere, cx, |all| all.retain(|b| *b != gone))),
                ))
        });
        let none = all.is_empty().then(|| hint("None", cx));
        div().flex().flex_col().gap_1().child(head).children(none).children(rows)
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
    use sshtabs_core::store::Server;

    use super::*;

    #[test]
    fn a_server_and_all_servers_have_their_own() {
        let folder = std::env::temp_dir().join(format!("sshtabs-bookmarks-{}", sshtabs_core::store::new_id()));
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
        assert_eq!(*list(&mut store, None).unwrap(), ["/Etc", "/var/log"]);
        assert!(list(&mut store, Some("not saved")).is_none());
        std::fs::remove_dir_all(folder).unwrap();
    }
}

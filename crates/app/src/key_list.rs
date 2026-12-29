//! The tab with the private keys: those kept in ShellHero, and files that are still in use.

use std::path::PathBuf;

use gpui_kit::{
    App, Context, Div, Entity, Render, SharedString, Subscription, Window,
    component::{
        ActiveTheme as _, IconName, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        menu::{DropdownMenu as _, PopupMenuItem},
        scroll::ScrollableElement as _,
    },
    div, prelude::*, px,
};
use shellhero_core::{
    APP_NAME,
    keys::inspect,
    store::{KeyChoice, Store, StoredKey},
};

use crate::{
    dialogs::{self, column, hint, keys, line},
    icons::{Art, ArtButton as _},
    shared::{self, Shared},
};

#[derive(Clone)]
enum Place {
    Stored(StoredKey),
    File(PathBuf),
}

#[derive(Clone)]
struct Row {
    place: Place,
    name: String,
    /// What uses it: the default, or servers by name.
    used_by: String,
    kind: String,
    public: String,
    fingerprint: String,
}

pub struct KeyList {
    rows: Vec<Row>,
    _changed: Subscription,
}

fn used_by(store: &Store, default: bool, uses: impl Fn(&KeyChoice) -> bool) -> String {
    let servers = store.servers.iter().filter(|s| uses(&s.key));
    let names = servers.map(|s| if s.name.is_empty() { s.host.clone() } else { s.name.clone() });
    default.then(|| "Default".to_string()).into_iter().chain(names).collect::<Vec<_>>().join(", ")
}

fn rows(store: &Store) -> Vec<Row> {
    let settings = &store.settings;
    let stored = store.keys.iter().map(|key| Row {
        name: key.name.clone(),
        used_by: used_by(
            store,
            settings.default_stored_key.as_ref() == Some(&key.id),
            |c| matches!(c, KeyChoice::Stored(id) if *id == key.id),
        ),
        kind: key.kind().into(),
        public: key.public_line(),
        fingerprint: key.fingerprint(),
        place: Place::Stored(key.clone()),
    });
    let default = settings.default_key.as_ref().filter(|_| settings.default_stored_key.is_none());
    let mut files: Vec<PathBuf> = default.cloned().into_iter().collect();
    for s in &store.servers {
        if let KeyChoice::Path(path) = &s.key
            && !files.contains(path)
        {
            files.push(path.clone());
        }
    }
    let files = files.into_iter().map(|path| {
        let pair = inspect(&path, None).ok();
        let public = pair.as_ref().map(|p| p.public_line()).unwrap_or_default();
        Row {
            // The end of a long path would be cut off, and that is the part that tells files apart.
            name: match (path.file_name(), path.parent()) {
                (Some(name), Some(dir)) => format!("{} ({})", name.display(), dir.display()),
                _ => path.display().to_string(),
            },
            used_by: used_by(store, default == Some(&path), |c| matches!(c, KeyChoice::Path(p) if *p == path)),
            kind: public.split(' ').next().unwrap_or_default().into(),
            fingerprint: pair.map(|p| p.fingerprint()).unwrap_or_default(),
            public,
            place: Place::File(path),
        }
    });
    let mut all: Vec<_> = stored.collect();
    all.sort_by_cached_key(|row| row.name.to_lowercase());
    all.extend(files);
    all
}

impl KeyList {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let changed = cx.observe_global::<Shared>(|this, cx| this.reload(cx));
        Self { rows: rows(&Shared::get(cx).store), _changed: changed }
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.rows = rows(&Shared::get(cx).store);
        cx.notify();
    }
}

fn rename(key: &StoredKey, window: &mut Window, cx: &mut App) {
    let id = key.id.clone();
    dialogs::ask_text("Rename key", "Rename", "Name", &key.name, window, cx, move |name, window, cx| {
        let name = name.trim();
        if name.is_empty() {
            return Err("Type a name.".into());
        }
        if Shared::get(cx).store.key_name_taken(name, &id) {
            return Err("Another key has this name.".into());
        }
        Shared::change(cx, |store| {
            if let Some(key) = store.keys.iter_mut().find(|k| k.id == id) {
                key.name = name.into();
            }
        })?;
        window.close_dialog(cx);
        Ok(())
    });
}

fn delete(key: &StoredKey, used_by: &str, window: &mut Window, cx: &mut App) {
    let id = key.id.clone();
    let text = if used_by.is_empty() {
        "This cannot be undone. Export it first if you may need it.".to_string()
    } else {
        format!("This cannot be undone. Export it first if you may need it. It is used by: {used_by}.")
    };
    dialogs::confirm(format!("Delete the key {}?", key.name), text, "Delete", window, cx, move |_, cx| {
        let done = Shared::change(cx, |store| {
            store.keys.retain(|k| k.id != id);
            if store.settings.default_stored_key.as_ref() == Some(&id) {
                store.settings.default_stored_key = None;
            }
        });
        if let Err(e) = done {
            crate::alert(&e, cx);
        }
    });
}

fn cells(texts: [SharedString; 3], fingerprint: SharedString, last: impl IntoElement) -> Div {
    let [name, used_by, kind] = texts;
    let cell = |text| div().min_w_0().truncate().child(text);
    line()
        .min_h(px(32.))
        .w_full()
        .px_2()
        .gap_3()
        .child(cell(name).flex_1())
        .child(cell(used_by).flex_1())
        .child(cell(kind).w(px(110.)).flex_none())
        .child(cell(fingerprint).flex_1())
        .child(div().w(px(40.)).flex_none().child(last))
}

fn row(i: usize, row: &Row, cx: &App) -> Div {
    let shown = row.clone();
    let menu = Button::new(("key-menu", i)).ghost().xsmall().icon(IconName::Ellipsis).dropdown_menu(move |menu, _, _| {
        let row = shown.clone();
        let public = row.public.clone();
        let none = public.is_empty();
        let menu = menu
            .item(PopupMenuItem::new("Show public key").disabled(none).on_click({
                let row = row.clone();
                move |_, window, cx| {
                    keys::show_public(&row.name, row.public.clone(), row.fingerprint.clone(), window, cx);
                }
            }))
            .item(PopupMenuItem::new("Copy public key").disabled(none).on_click(move |_, _, cx| {
                shared::copy(public.clone(), cx);
            }));
        match row.place {
            Place::File(path) => menu.item(PopupMenuItem::new(format!("Store in {APP_NAME}...")).on_click(move |_, window, cx| {
                keys::add(path.clone(), true, None, window, cx);
            })),
            Place::Stored(key) => {
                let (default, export, named, gone) = (key.id.clone(), key.clone(), key.clone(), key);
                let used_by = row.used_by;
                menu.item(PopupMenuItem::new("Use as default").on_click(move |_, _, cx| {
                    if let Err(e) = Shared::change(cx, |store| store.settings.default_stored_key = Some(default.clone())) {
                        crate::alert(&e, cx);
                    }
                }))
                .item(PopupMenuItem::new("Export...").on_click(move |_, window, cx| keys::export(&export, window, cx)))
                .item(PopupMenuItem::new("Rename...").on_click(move |_, window, cx| rename(&named, window, cx)))
                .separator()
                .item(PopupMenuItem::new("Delete...").on_click(move |_, window, cx| delete(&gone, &used_by, window, cx)))
            }
        }
    });
    let kind = if row.kind.is_empty() { "Not readable".into() } else { row.kind.clone() };
    cells(
        [row.name.clone(), row.used_by.clone(), kind].map(Into::into),
        row.fingerprint.clone().into(),
        menu,
    )
    .hover(|s| s.bg(cx.theme().list_hover))
}

impl Render for KeyList {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let top = line()
            .child(Button::new("new-key").small().outline().art_label(Art::New, "New key", true).on_click(
                |_, window, cx| keys::generate(window, cx),
            ))
            .child(Button::new("add-key").small().outline().art_label(Art::FolderOpen, "Add from file", true).on_click(
                |_, window, cx| dialogs::pick_file(window, cx, |path, window, cx| keys::add(path, false, None, window, cx)),
            ));
        let part = |stored: bool| {
            let these = self.rows.iter().enumerate();
            these.filter(move |(_, r)| matches!(r.place, Place::Stored(_)) == stored).map(|(i, r)| row(i, r, cx)).collect::<Vec<_>>()
        };
        let (stored, files) = (part(true), part(false));
        let heading = cells(["Name", "Used by", "Type"].map(Into::into), "Fingerprint".into(), div())
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .border_b_1()
            .border_color(cx.theme().border);
        let list = column()
            .gap_0()
            .child(heading)
            .when(stored.is_empty(), |list| list.child(hint("No stored keys yet.", cx).p_2()))
            .children(stored)
            .when(!files.is_empty(), |list| list.child(hint("Key files in use", cx).px_2().pt_4().pb_1()).children(files));
        column()
            .size_full()
            .p_2()
            .gap_2()
            .child(top)
            // The outer element keeps its height, so that the list inside can scroll.
            .child(div().flex_1().min_h_0().child(list.size_full().overflow_y_scrollbar()))
    }
}

/// The page of the tab.
pub fn page(cx: &mut App) -> Entity<KeyList> {
    cx.new(KeyList::new)
}

#[cfg(test)]
mod tests {
    use super::*;
    use shellhero_core::store::Server;

    #[test]
    fn keys_say_what_uses_them() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path()).unwrap();
        let key = |id: &str| StoredKey { id: id.into(), name: id.to_uppercase(), ..Default::default() };
        store.keys = vec![key("b"), key("a")];
        store.settings.default_stored_key = Some("a".into());
        // Not used, because the stored one goes first.
        store.settings.default_key = Some("C:/none".into());
        let server = |name: &str, key| Server { name: name.into(), key, ..Default::default() };
        store.servers = vec![
            server("one", KeyChoice::Stored("a".into())),
            server("two", KeyChoice::Path("C:/file".into())),
            server("three", KeyChoice::Path("C:/file".into())),
            server("four", KeyChoice::Default),
        ];
        let all = |store: &Store| rows(store).into_iter().map(|r| (r.name, r.used_by)).collect::<Vec<_>>();
        let expected = [("A", "Default, one"), ("B", ""), ("file (C:/)", "two, three")];
        assert_eq!(all(&store), expected.map(|(a, b)| (a.to_string(), b.to_string())));
        store.use_stored_key("C:/file".as_ref(), "b");
        assert_eq!(all(&store)[1..], [("B".to_string(), "two, three".to_string())]);
    }
}

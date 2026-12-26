//! Making, adding and exporting the private keys kept in SshTabs.

use std::{
    path::{Path, PathBuf},
    rc::Rc,
};

use gpui_kit::{
    App, Context, Entity, Focusable as _, Render, Window,
    component::{
        Disableable as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputState},
    },
    div, prelude::*,
};
use sshtabs_core::{
    keys::{self, KeyError, KeyKind, KeyPair},
    ssh::known_hosts::ssh_dir,
    store::StoredKey,
};
use zeroize::Zeroizing;

use super::{buttons, cancel, choices, column, hint, line, problem, row, secret, text, value};
use crate::shared::{self, Shared};

/// Gets the id of the new key.
type Done = Rc<dyn Fn(String, &mut Window, &mut App)>;

const TAKEN: &str = "Another key has this name.";

/// Whether a key saved here would be in the way of another one.
fn taken(path: &Path) -> bool {
    path.exists() || path.with_added_extension("pub").exists()
}

/// The name itself, or with the first number that makes it free.
fn free(stem: &str, taken: impl Fn(&str) -> bool) -> String {
    (1..)
        .map(|n| if n == 1 { stem.to_owned() } else { format!("{stem}-{n}") })
        .find(|name| !taken(name))
        .expect("there is always a free number")
}

fn free_name(stem: &str, cx: &App) -> String {
    let store = &Shared::get(cx).store;
    free(if stem.is_empty() { "key" } else { stem }, |name| store.key_name_taken(name, ""))
}

fn hidden(input: &Entity<InputState>, cx: &App) -> Option<Zeroizing<String>> {
    let text = Zeroizing::new(input.read(cx).value().to_string());
    (!text.is_empty()).then_some(text)
}

/// Error texts start in lower case, so they can be part of a longer sentence.
pub fn sentence(e: &dyn std::fmt::Display) -> String {
    let text = e.to_string();
    let mut chars = text.chars();
    let first = chars.next().map(|c| c.to_uppercase().to_string()).unwrap_or_default();
    format!("{first}{}.", chars.as_str().trim_end_matches('.'))
}

enum Source {
    New { rsa: bool, comment: Entity<InputState> },
    File { path: Entity<InputState>, passphrase: Entity<InputState> },
}

/// A key that is about to be stored.
struct KeyForm {
    name: Entity<InputState>,
    source: Source,
    /// Use it wherever its file is used now.
    replace: bool,
    busy: bool,
    error: Option<String>,
    done: Option<Done>,
}

pub fn generate(window: &mut Window, cx: &mut App) {
    let source = Source::New { rsa: false, comment: text("", "Optional, such as your PC's name", window, cx) };
    open("New key", "key", source, false, None, window, cx);
}

/// Stores a key file. With `replace` it is used wherever the file is used now.
pub fn add(path: PathBuf, replace: bool, done: Option<Done>, window: &mut Window, cx: &mut App) {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let source = Source::File {
        path: text(&path.display().to_string(), "Path to a key file", window, cx),
        passphrase: secret("Only if the key has one", window, cx),
    };
    open("Add key", &stem, source, replace, done, window, cx);
}

fn open(title: &'static str, stem: &str, source: Source, replace: bool, done: Option<Done>, window: &mut Window, cx: &mut App) {
    let name = text(&free_name(stem, cx), "Name", window, cx);
    let first = match &source {
        Source::New { .. } => name.clone(),
        Source::File { passphrase, .. } => passphrase.clone(),
    };
    let form = cx.new(|_| KeyForm { name, source, replace, busy: false, error: None, done });
    super::show(title, 600., form, KeyForm::save, window, cx);
    window.defer(cx, move |window, cx| first.focus_handle(cx).focus(window, cx));
}

impl KeyForm {
    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let name = value(&self.name, cx);
        if name.is_empty() {
            return self.fail("Type a name.".into(), cx);
        }
        if Shared::get(cx).store.key_name_taken(&name, "") {
            return self.fail(TAKEN.into(), cx);
        }
        let mut file = None;
        let make: Box<dyn FnOnce() -> Result<KeyPair, KeyError> + Send> = match &self.source {
            Source::New { rsa, comment } => {
                let kind = if *rsa { KeyKind::Rsa4096 } else { KeyKind::Ed25519 };
                let comment = value(comment, cx);
                Box::new(move || keys::generate(kind, &comment, None))
            }
            Source::File { path, passphrase } => {
                let path = PathBuf::from(value(path, cx).trim_matches('"'));
                let passphrase = hidden(passphrase, cx);
                file = self.replace.then(|| path.clone());
                Box::new(move || keys::read_any(&path, passphrase.as_ref().map(|p| p.as_str())))
            }
        };
        self.busy = true;
        self.error = None;
        // Making an RSA key and undoing a passphrase are slow.
        let work = cx.background_executor().spawn(async move {
            let pair = make().map_err(|e| sentence(&e))?;
            StoredKey::new(&name, &pair)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                let id = result.and_then(|key| {
                    let id = key.id.clone();
                    Shared::change(cx, |store| {
                        store.keys.push(key);
                        if let Some(file) = &file {
                            store.use_stored_key(file, &id);
                        }
                    })?;
                    Ok(id)
                });
                match id {
                    Ok(id) => {
                        window.close_dialog(cx);
                        if let Some(done) = this.done.clone() {
                            window.defer(cx, move |window, cx| done(id, window, cx));
                        }
                    }
                    Err(e) => this.error = Some(e),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn fail(&mut self, text: String, cx: &mut Context<Self>) {
        self.error = Some(text);
        cx.notify();
    }
}

impl Render for KeyForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity();
        let small = |input: &Entity<InputState>| Input::new(input).small();
        let used = Shared::get(cx).store.key_name_taken(&value(&self.name, cx), "");
        let form = column()
            .child(row("Name", small(&self.name)))
            .when(used && !self.busy, |form| form.child(row("", problem(TAKEN, cx))));
        let (form, ok) = match &self.source {
            Source::New { rsa, comment } => (
                form.child(row(
                    "Type",
                    choices("kind", &["Ed25519", "RSA 4096"], usize::from(*rsa), move |i, _, cx| {
                        this.update(cx, |this, cx| {
                            if let Source::New { rsa, .. } = &mut this.source {
                                *rsa = i == 1;
                            }
                            cx.notify();
                        });
                    }),
                ))
                .child(row("", hint("Ed25519 is best. Use RSA only for old servers that need it.", cx)))
                .child(row("Comment", small(comment))),
                "Create",
            ),
            Source::File { path, passphrase } => (
                form.child(row("File", small(path)))
                    .child(row("Its passphrase", small(passphrase).mask_toggle()))
                    .child(row("", hint("The file stays as it is.", cx))),
                "Add",
            ),
        };
        form.children(self.error.clone().map(|e| problem(e, cx))).child(
            buttons().child(cancel()).child(
                Button::new("save-key").primary().label(ok).loading(self.busy).disabled(self.busy || used).on_click(
                    cx.listener(|this, _, window, cx| this.save(window, cx)),
                ),
            ),
        )
    }
}

struct ExportForm {
    id: String,
    path: Entity<InputState>,
    pass: Entity<InputState>,
    again: Entity<InputState>,
    error: Option<String>,
}

pub fn export(key: &StoredKey, window: &mut Window, cx: &mut App) {
    // Names may hold characters that files cannot.
    let stem: String = key.name.chars().map(|c| if "\\/:*?\"<>|".contains(c) { '-' } else { c }).collect();
    let path = ssh_dir().join(free(&stem, |name| taken(&ssh_dir().join(name))));
    let form = ExportForm {
        id: key.id.clone(),
        path: text(&path.display().to_string(), "Where to save it", window, cx),
        pass: secret("Optional", window, cx),
        again: secret("Repeat the passphrase", window, cx),
        error: None,
    };
    let form = cx.new(|_| form);
    super::show(format!("Export {}", key.name), 600., form, ExportForm::save, window, cx);
}

impl ExportForm {
    fn run(&self, cx: &App) -> Result<PathBuf, String> {
        let pass = hidden(&self.pass, cx);
        if pass != hidden(&self.again, cx) {
            return Err("The two passphrases are not the same.".into());
        }
        let path = PathBuf::from(value(&self.path, cx).trim_matches('"'));
        if !path.is_absolute() {
            return Err("Type the whole path of the new file.".into());
        }
        let key = Shared::get(cx).store.key(&self.id).ok_or("This key was deleted.")?;
        key.open()
            .and_then(|pair| pair.with_passphrase(pass.as_ref().map(|p| p.as_str())))
            .and_then(|pair| pair.save_new(&path))
            .map_err(|e| sentence(&e))?;
        Ok(path)
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.run(cx) {
            Ok(path) => {
                window.close_dialog(cx);
                shared::notice(format!("Saved {}", path.display()), cx);
            }
            Err(e) => self.error = Some(e),
        }
        cx.notify();
    }
}

impl Render for ExportForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let small = |input: &Entity<InputState>| Input::new(input).small();
        let path = value(&self.path, cx);
        let used = !path.is_empty() && taken(Path::new(&path));
        column()
            .child(row("Save as", small(&self.path)))
            .when(used, |form| {
                form.child(row("", problem("This file already exists. It will not be replaced: choose another name.", cx)))
            })
            .child(row("New passphrase", small(&self.pass).mask_toggle()))
            .child(row("Repeat it", small(&self.again).mask_toggle()))
            .children(self.error.clone().map(|e| problem(e, cx)))
            .child(buttons().child(cancel()).child(
                Button::new("export").primary().label("Export").disabled(used).on_click(
                    cx.listener(|this, _, window, cx| this.save(window, cx)),
                ),
            ))
    }
}

struct PublicKey {
    line: String,
    fingerprint: String,
}

/// Shows what goes into a server's authorized_keys.
pub fn show_public(name: &str, line: String, fingerprint: String, window: &mut Window, cx: &mut App) {
    let view = cx.new(|_| PublicKey { line, fingerprint });
    super::show(format!("Public key of {name}"), 640., view, |_, window, cx| window.close_dialog(cx), window, cx);
}

impl Render for PublicKey {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let copy = self.line.clone();
        column()
            .child(div().text_sm().child("Add this to ~/.ssh/authorized_keys on the server:"))
            .child(div().font_family("Consolas").text_sm().child(self.line.clone()))
            .child(hint(self.fingerprint.clone(), cx))
            .child(line().justify_end().child(Button::new("copy-key").primary().label("Copy").on_click(
                move |_, window, cx| {
                    shared::copy(copy.clone(), cx);
                    window.close_dialog(cx);
                },
            )))
    }
}

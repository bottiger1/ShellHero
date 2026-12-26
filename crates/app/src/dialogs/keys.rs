//! Making keys, converting PuTTY keys and showing public keys.

use std::{path::{Path, PathBuf}, rc::Rc};

use gpui_kit::{
    App, Context, Entity, Render, Window,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        input::{Input, InputState},
        scroll::ScrollableElement as _,
    },
    div, prelude::*, px,
};
use sshtabs_core::{
    keys::{self, KeyError, KeyKind, KeyPair},
    ssh::known_hosts::ssh_dir,
};
use zeroize::Zeroizing;

use crate::shared::Shared;
use super::{buttons, choices, column, hint, line, problem, row, secret, text, value};

type OnKey = Rc<dyn Fn(PathBuf, &mut Window, &mut App)>;

struct Shown {
    public: String,
    fingerprint: String,
    /// Where the key is.
    path: PathBuf,
    /// Which key it is, such as "Saved as".
    about: &'static str,
}

pub struct KeysForm {
    page: usize,
    rsa: bool,
    name: Entity<InputState>,
    comment: Entity<InputState>,
    pass: Entity<InputState>,
    again: Entity<InputState>,
    source: Entity<InputState>,
    old_pass: Entity<InputState>,
    target: Entity<InputState>,
    change_pass: bool,
    busy: bool,
    error: Option<String>,
    shown: Option<Shown>,
    /// It fills a tab instead of a window.
    tab: bool,
    /// Set when another form is waiting for the converted key.
    done: Option<OnKey>,
}

/// Whether a key saved here would be in the way of another one.
fn taken(path: &Path) -> bool {
    path.exists() || path.with_added_extension("pub").exists()
}

/// A path in the .ssh folder that is not taken yet.
fn free_name(stem: &str) -> PathBuf {
    (1..)
        .map(|n| ssh_dir().join(if n == 1 { stem.to_owned() } else { format!("{stem}-{n}") }))
        .find(|p| !taken(p))
        .expect("there is always a free number")
}

fn form(window: &mut Window, cx: &mut App) -> KeysForm {
    KeysForm {
        page: 0,
        rsa: false,
        name: text(&free_name("id_ed25519").display().to_string(), "", window, cx),
        comment: text("", "Optional, such as your PC's name", window, cx),
        pass: secret("Optional", window, cx),
        again: secret("Repeat the passphrase", window, cx),
        source: text("", "Path to a key file", window, cx),
        old_pass: secret("Only if the key has one", window, cx),
        target: text("", "Where to save the new key", window, cx),
        change_pass: false,
        busy: false,
        error: None,
        shown: None,
        tab: false,
        done: None,
    }
}

/// The contents of the Keys tab.
pub fn page(window: &mut Window, cx: &mut App) -> Entity<KeysForm> {
    let form = KeysForm { tab: true, ..form(window, cx) };
    cx.new(|_| form)
}

/// Lets the user choose a private key. A .ppk is converted first.
pub fn choose(window: &mut Window, cx: &mut App, chosen: impl Fn(PathBuf, &mut Window, &mut App) + 'static) {
    super::pick_file(window, cx, move |path, window, cx| {
        if !keys::is_ppk(&path) {
            return chosen(path, window, cx);
        }
        let mut form = form(window, cx);
        form.page = 1;
        form.done = Some(Rc::new(chosen));
        form.set_source(&path, window, cx);
        let form = cx.new(|_| form);
        super::show("Convert this PuTTY key", 600., form, |_, _, _| {}, window, cx);
    });
}

impl KeysForm {
    fn set_source(&self, path: &Path, window: &mut Window, cx: &mut App) {
        self.source.update(cx, |i, cx| i.set_value(path.display().to_string(), window, cx));
        let stem = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let target = free_name(&stem).display().to_string();
        self.target.update(cx, |i, cx| i.set_value(target, window, cx));
    }

    fn hidden(input: &Entity<InputState>, cx: &App) -> Option<Zeroizing<String>> {
        let text = Zeroizing::new(input.read(cx).value().to_string());
        (!text.is_empty()).then_some(text)
    }

    /// Reads the new passphrase, checking that both fields agree.
    fn new_pass(&self, cx: &App) -> Result<Option<Zeroizing<String>>, String> {
        let pass = Self::hidden(&self.pass, cx);
        if pass != Self::hidden(&self.again, cx) {
            return Err("The two passphrases are not the same.".into());
        }
        Ok(pass)
    }

    /// Runs slow key work away from the window, then saves and shows the result.
    fn work(
        &mut self,
        save_to: PathBuf,
        make: impl FnOnce() -> Result<KeyPair, KeyError> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.busy = true;
        self.error = None;
        let work = cx.background_executor().spawn(async move {
            let pair = make()?;
            pair.save_new(&save_to)?;
            Ok::<_, KeyError>(Shown {
                public: pair.public_line(),
                fingerprint: pair.fingerprint(),
                path: save_to,
                about: "Saved as",
            })
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(shown) => {
                        if let Some(done) = this.done.clone() {
                            let path = shown.path.clone();
                            window.close_dialog(cx);
                            window.defer(cx, move |window, cx| done(path, window, cx));
                        }
                        for input in [&this.pass, &this.again, &this.old_pass] {
                            input.update(cx, |i, cx| i.set_value("", window, cx));
                        }
                        // So that the next key does not start with a name that is taken.
                        let stem = if this.rsa { "id_rsa" } else { "id_ed25519" };
                        let next = free_name(stem).display().to_string();
                        this.name.update(cx, |i, cx| i.set_value(next, window, cx));
                        for input in [&this.source, &this.target] {
                            input.update(cx, |i, cx| i.set_value("", window, cx));
                        }
                        this.shown = Some(shown);
                    }
                    Err(e) => this.error = Some(sentence(&e)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn generate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pass = match self.new_pass(cx) {
            Ok(pass) => pass,
            Err(e) => return self.fail(e, cx),
        };
        let path = value(&self.name, cx);
        if path.is_empty() {
            return self.fail("Type where to save the key.", cx);
        }
        let kind = if self.rsa { KeyKind::Rsa4096 } else { KeyKind::Ed25519 };
        let comment = value(&self.comment, cx);
        self.work(path.into(), move || keys::generate(kind, &comment, pass.as_ref().map(|p| p.as_str())), window, cx);
    }

    fn convert(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let old = Self::hidden(&self.old_pass, cx);
        let new = if self.change_pass {
            match self.new_pass(cx) {
                Ok(pass) => pass,
                Err(e) => return self.fail(e, cx),
            }
        } else {
            old.clone()
        };
        let (from, to) = (value(&self.source, cx), value(&self.target, cx));
        if from.is_empty() || to.is_empty() {
            return self.fail("Choose the .ppk file and where to save the new key.", cx);
        }
        let from = PathBuf::from(from.trim_matches('"'));
        self.work(
            to.into(),
            move || keys::convert_ppk(&from, old.as_ref().map(|p| p.as_str()), new.as_ref().map(|p| p.as_str())),
            window,
            cx,
        );
    }

    /// Shows the public half of the default key, if there is one.
    fn show_default(&mut self, cx: &mut Context<Self>) {
        let settings = Shared::settings(cx);
        let Some(path) = settings.default_key.clone() else { return };
        // Without it, a key that needs it says so.
        let passphrase = settings.default_key_passphrase.as_ref().and_then(|p| p.reveal().ok());
        self.inspect(&path, passphrase.as_ref().map(|p| p.as_str()), "Default key:", cx);
    }

    fn inspect(&mut self, path: &Path, passphrase: Option<&str>, about: &'static str, cx: &mut Context<Self>) {
        match keys::inspect(path, passphrase) {
            Ok(pair) => {
                self.error = None;
                self.shown = Some(Shown {
                    public: pair.public_line(),
                    fingerprint: pair.fingerprint(),
                    path: path.into(),
                    about,
                });
            }
            Err(e) => {
                self.shown = None;
                self.error = Some(sentence(&e));
            }
        }
        cx.notify();
    }

    fn fail(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.error = Some(text.into());
        cx.notify();
    }
}

/// Error texts start in lower case, so they can be part of a longer sentence.
pub fn sentence(e: &dyn std::fmt::Display) -> String {
    let text = e.to_string();
    let mut chars = text.chars();
    let first = chars.next().map(|c| c.to_uppercase().to_string()).unwrap_or_default();
    format!("{first}{}.", chars.as_str().trim_end_matches('.'))
}

impl Render for KeysForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity();
        let small = |input: &Entity<InputState>| Input::new(input).small();
        let passes = |form: gpui_kit::Div| {
            form.child(row("New passphrase", small(&self.pass).mask_toggle()))
                .child(row("Repeat it", small(&self.again).mask_toggle()))
        };
        let in_use = |input: &Entity<InputState>| {
            let path = value(input, cx);
            (!path.is_empty() && taken(Path::new(&path)))
                .then(|| row("", problem("A key with this name already exists. It will not be replaced: choose another name.", cx)))
        };
        let (name_used, target_used) = (in_use(&self.name), in_use(&self.target));
        let (name_taken, target_taken) = (name_used.is_some(), target_used.is_some());
        let mut form = column();
        if self.done.is_none() {
            let this = this.clone();
            form = form.child(choices("page", &["Generate", "Convert .ppk", "Show public key"], self.page, move |i, _, cx| {
                this.update(cx, |this, cx| {
                    (this.page, this.error, this.shown) = (i, None, None);
                    if i == 2 {
                        this.show_default(cx);
                    }
                    cx.notify();
                });
            }));
        }
        form = match self.page {
            0 => {
                let this = this.clone();
                let form = form
                    .child(row(
                        "Type",
                        choices("kind", &["Ed25519", "RSA 4096"], usize::from(self.rsa), move |i, window, cx| {
                            this.update(cx, |this, cx| {
                                this.rsa = i == 1;
                                let stem = if this.rsa { "id_rsa" } else { "id_ed25519" };
                                let path = free_name(stem).display().to_string();
                                this.name.update(cx, |input, cx| input.set_value(path, window, cx));
                                cx.notify();
                            });
                        }),
                    ))
                    .child(row("", hint("Ed25519 is best. Use RSA only for old servers that need it.", cx)))
                    .child(row("Save as", small(&self.name)))
                    .children(name_used)
                    .child(row("Comment", small(&self.comment)));
                passes(form).child(buttons().child(
                    Button::new("generate").primary().label("Generate").loading(self.busy).disabled(self.busy || name_taken).on_click(
                        cx.listener(|this, _, window, cx| this.generate(window, cx)),
                    ),
                ))
            }
            1 => {
                let browse = Button::new("browse-ppk").small().outline().label("Browse...").on_click(cx.listener(
                    |_, _, window, cx| {
                        let this = cx.entity();
                        super::pick_file(window, cx, move |path, window, cx| {
                            this.update(cx, |this, cx| {
                                this.set_source(&path, window, cx);
                                cx.notify();
                            });
                        });
                    },
                ));
                let form = form
                    .child(hint("Makes an OpenSSH copy. The .ppk file stays as it is, so PuTTY keeps working.", cx))
                    .child(row("PuTTY key", line().child(div().flex_1().child(small(&self.source))).child(browse)))
                    .child(row("Its passphrase", small(&self.old_pass).mask_toggle()))
                    .child(row("Save as", small(&self.target)))
                    .children(target_used)
                    .child(row(
                        "",
                        Checkbox::new("change-pass")
                            .label("Use a different passphrase for the new key")
                            .checked(self.change_pass)
                            .on_click(cx.listener(|this, on: &bool, _, cx| {
                                this.change_pass = *on;
                                cx.notify();
                            })),
                    ));
                let form = if self.change_pass { passes(form) } else { form };
                form.child(buttons().child(
                    Button::new("convert").primary().label("Convert").loading(self.busy).disabled(self.busy || target_taken).on_click(
                        cx.listener(|this, _, window, cx| this.convert(window, cx)),
                    ),
                ))
            }
            _ => {
                let none = Shared::settings(cx).default_key.is_none();
                form.child(
                    line()
                        .child(Button::new("default-key").small().outline().label("Default key").disabled(none).on_click(
                            cx.listener(|this, _, _, cx| this.show_default(cx)),
                        ))
                        .child(Button::new("pick-key").small().outline().label("Choose a private key...").on_click(
                            cx.listener(|_, _, window, cx| {
                                let this = cx.entity();
                                super::pick_file(window, cx, move |path, _, cx| {
                                    this.update(cx, |this, cx| this.inspect(&path, None, "Key:", cx));
                                });
                            }),
                        )),
                )
                .when(none, |form| form.child(hint("No default key is set. You can choose one in Settings.", cx)))
            }
        };
        form = form.children(self.error.clone().map(|e| problem(e, cx)));
        if let Some(shown) = &self.shown {
            let copy = shown.public.clone();
            form = form.child(
                column()
                    .gap_2()
                    .p_3()
                    .rounded_md()
                    .bg(cx.theme().secondary)
                    .text_sm()
                    .child(div().child(format!("{} {}", shown.about, shown.path.display())))
                    .child(div().child("Public key, to add to ~/.ssh/authorized_keys on the server:"))
                    .child(div().font_family("Consolas").child(shown.public.clone()))
                    .child(div().font_family("Consolas").child(shown.fingerprint.clone()))
                    .child(div().child(Button::new("copy-key").small().primary().label("Copy public key").on_click(
                        move |_, _, cx| crate::shared::copy(copy.clone(), cx),
                    ))),
            );
        }
        if self.tab {
            // The outer element keeps its height, so that the form inside can scroll.
            return div().size_full().child(column().p_4().child(form.max_w(px(640.))).overflow_y_scrollbar());
        }
        super::sheet(form, div(), window)
    }
}

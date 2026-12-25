//! Bringing servers over from putty-nd, with a preview first.

use std::{collections::HashMap, path::PathBuf};

use gpui_kit::{
    App, Context, Entity, Render, Window,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        input::{Input, InputState},
    },
    div, prelude::*,
};
use sshtabs_core::{
    import::{self, ImportPlan, Places},
    ssh::known_hosts::{KnownHosts, ssh_dir},
};
use zeroize::Zeroizing;

use super::{buttons, cancel, column, hint, line, problem, row, secret};
use crate::shared::Shared;

struct ImportForm {
    plan: Option<ImportPlan>,
    passphrases: Vec<(PathBuf, Entity<InputState>)>,
    /// What happened, once the import has run.
    result: Option<(String, Vec<String>)>,
}

/// Whether putty-nd has anything to import.
pub fn available() -> bool {
    matches!(import::read_registry(), Ok(Some(raw)) if raw.sessions.values().any(|s| {
        s.get("HostName").is_some_and(|h| !h.is_empty())
    }))
}

pub fn open(window: &mut Window, cx: &mut App) {
    let plan = match import::read_registry() {
        Ok(Some(raw)) => import::plan(&raw, &Shared::get(cx).store),
        Ok(None) => return crate::alert("There are no putty-nd or PuTTY sessions to import on this PC.", cx),
        Err(e) => return crate::alert(&format!("The putty-nd sessions could not be read: {e}."), cx),
    };
    let passphrases =
        plan.locked_keys.iter().map(|p| (p.clone(), secret("Passphrase", window, cx))).collect();
    let form = cx.new(|_| ImportForm { plan: Some(plan), passphrases, result: None });
    super::show("Import from putty-nd", 700., form, |_, _, _| {}, window, cx);
}

impl ImportForm {
    fn run(&mut self, cx: &mut Context<Self>) {
        let Some(plan) = self.plan.take() else { return };
        let count = plan.servers.iter().filter(|c| c.import).count();
        let passphrases: HashMap<_, _> = self
            .passphrases
            .iter()
            .map(|(path, input)| (path.clone(), Zeroizing::new(input.read(cx).value().to_string())))
            .filter(|(_, p)| !p.is_empty())
            .collect();
        let places = Places { keys: ssh_dir(), known_hosts: KnownHosts::default_path() };
        let mut problems = Vec::new();
        let saved = Shared::change(cx, |store| problems = import::apply(plan, store, &passphrases, &places));
        problems.extend(saved.err());
        let text = if count == 1 { "Imported 1 server.".into() } else { format!("Imported {count} servers.") };
        self.result = Some((text, problems));
        cx.notify();
    }

    fn tick(&mut self, f: impl Fn(&mut import::Candidate), cx: &mut Context<Self>) {
        if let Some(plan) = &mut self.plan {
            plan.servers.iter_mut().for_each(f);
            cx.notify();
        }
    }
}

impl Render for ImportForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(plan) = &self.plan else {
            let (text, problems) = self.result.clone().unwrap_or_default();
            return column()
                .child(div().child(text))
                .children(problems.into_iter().map(|p| problem(p, cx)))
                .child(hint("Your putty-nd settings and .ppk files were not changed.", cx))
                .child(buttons().child(
                    Button::new("done").primary().label("Done").on_click(|_, window, cx| window.close_dialog(cx)),
                ));
        };
        let chosen = plan.servers.iter().filter(|c| c.import).count();
        let rows = plan.servers.iter().enumerate().map(|(i, c)| {
            let s = &c.server;
            let place = if s.folder.is_empty() { String::new() } else { format!("{} / ", s.folder) };
            let user = if s.username.is_empty() { String::new() } else { format!("{}@", s.username) };
            let mut notes = c.notes.clone();
            if c.exists {
                notes.insert(0, "Already in SshTabs".into());
            }
            div()
                .flex()
                .items_start()
                .gap_3()
                .py_1()
                .border_b_1()
                .border_color(cx.theme().border)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Checkbox::new(("import", i)).label(format!("{place}{}", s.name)).checked(c.import).on_click(
                            cx.listener(move |this, on: &bool, _, cx| {
                                if let Some(plan) = &mut this.plan {
                                    plan.servers[i].import = *on;
                                    cx.notify();
                                }
                            }),
                        ))
                        .child(hint(format!("{user}{}:{}", s.host, s.port), cx).pl_6())
                        .children(notes.into_iter().map(|n| hint(n, cx).pl_6())),
                )
                .when(c.password.is_some(), |row| {
                    row.child(
                        Checkbox::new(("password", i)).label("Password").checked(c.import && c.import_password).on_click(
                            cx.listener(move |this, on: &bool, _, cx| {
                                if let Some(plan) = &mut this.plan {
                                    plan.servers[i].import_password = *on;
                                    cx.notify();
                                }
                            }),
                        ),
                    )
                })
        });
        let form = column()
            .child(hint(
                "Nothing in putty-nd is changed. Keys are copied to your .ssh folder in OpenSSH's format.",
                cx,
            ))
            .children((!self.passphrases.is_empty()).then(|| {
                column()
                    .child(hint("These keys need their passphrase to be converted. Leave it empty to skip the key.", cx))
                    .children(self.passphrases.iter().map(|(path, input)| {
                        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                        row(name, Input::new(input).small().mask_toggle())
                    }))
            }))
            .child(
                line()
                    .child(Button::new("all").small().outline().label("Tick all").on_click(
                        cx.listener(|this, _, _, cx| this.tick(|c| c.import = true, cx)),
                    ))
                    .child(Button::new("none").small().outline().label("Tick none").on_click(
                        cx.listener(|this, _, _, cx| this.tick(|c| c.import = false, cx)),
                    )),
            )
            .child(div().pr_3().children(rows))
            .children(plan.notes.iter().map(|n| hint(n.clone(), cx)));
        let import = Button::new("import")
            .primary()
            .label(format!("Import {chosen}"))
            .disabled(chosen == 0)
            .on_click(cx.listener(|this, _, _, cx| this.run(cx)));
        super::sheet(form, buttons().child(cancel()).child(import), window)
    }
}

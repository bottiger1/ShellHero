//! Adding and editing a saved server.

use std::path::PathBuf;

use gpui_kit::{
    App, Context, Entity, Render, Window,
    component::{
        IconName, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        input::{Input, InputState},
    },
    div, prelude::*, px,
};
use sshtabs_core::{
    keys::is_ppk,
    store::{KeyChoice, PqMode, Proxy, Server, Tunnel, clean_folder, read_address},
};

use super::{SecretField, buttons, cancel, choices, column, dropdown, heading, hint, line, problem, row, text, value};
use crate::{shared::Shared, tunnels};

struct ServerForm {
    server: Server,
    /// This is what new servers start with, not a server.
    defaults: bool,
    name: Entity<InputState>,
    folder: Entity<InputState>,
    host: Entity<InputState>,
    port: Entity<InputState>,
    username: Entity<InputState>,
    password: SecretField,
    key: usize,
    key_path: Entity<InputState>,
    passphrase: SecretField,
    proxy: bool,
    proxy_host: Entity<InputState>,
    proxy_port: Entity<InputState>,
    proxy_user: Entity<InputState>,
    proxy_password: SecretField,
    error: Option<String>,
}

pub fn edit(server: Server, new: bool, window: &mut Window, cx: &mut App) {
    open(server, if new { "New server" } else { "Edit server" }, false, window, cx);
}

/// Edits what new servers start with.
pub fn edit_defaults(window: &mut Window, cx: &mut App) {
    let server = Shared::settings(cx).new_server();
    open(server, "Defaults for new servers", true, window, cx);
}

fn open(mut server: Server, title: &'static str, defaults: bool, window: &mut Window, cx: &mut App) {
    // Older versions had a third choice for not using a key.
    if server.key == KeyChoice::None {
        (server.key, server.use_key) = (KeyChoice::Default, false);
    }
    let (key, path) = match &server.key {
        KeyChoice::Path(p) => (1, p.display().to_string()),
        _ => (0, String::new()),
    };
    let proxy = server.proxy.clone().unwrap_or(Proxy { port: 1080, ..Default::default() });
    let form = ServerForm {
        name: text(&server.name, "Same as the host", window, cx),
        folder: text(&server.folder, "Top level", window, cx),
        host: text(&server.host, "example.com", window, cx),
        port: text(&server.port.to_string(), "22", window, cx),
        username: text(&server.username, "Asked when connecting", window, cx),
        password: SecretField::new(server.password.clone(), window, cx),
        key,
        key_path: text(&path, "Path to an OpenSSH private key", window, cx),
        passphrase: SecretField::new(server.key_passphrase.clone(), window, cx),
        proxy: server.proxy.is_some(),
        proxy_host: text(&proxy.host, "Proxy host", window, cx),
        proxy_port: text(&proxy.port.to_string(), "1080", window, cx),
        proxy_user: text(&proxy.username, "Optional", window, cx),
        proxy_password: SecretField::new(proxy.password, window, cx),
        server,
        defaults,
        error: None,
    };
    let focus = if defaults { form.username.clone() } else if form.server.host.is_empty() { form.host.clone() } else { form.name.clone() };
    let form = cx.new(|_| form);
    super::show(title, 680., form, ServerForm::save, window, cx);
    window.defer(cx, move |window, cx| focus.update(cx, |input, cx| input.focus(window, cx)));
}

fn port(text: &str, name: &str) -> Result<u16, String> {
    text.parse().ok().filter(|p| *p > 0).ok_or_else(|| format!("{name} must be a number from 1 to 65535."))
}

/// A path as typed or pasted, without the quotes Explorer adds.
pub fn key_file(text: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(text.trim().trim_matches('"'));
    if path.as_os_str().is_empty() {
        return Err("Choose a private key file.".into());
    }
    if is_ppk(&path) {
        return Err("This is a PuTTY key (.ppk). Use Browse to choose it and convert it.".into());
    }
    if !path.is_file() {
        return Err(format!("There is no key file at {}.", path.display()));
    }
    Ok(path)
}

impl ServerForm {
    fn read(&self, cx: &App) -> Result<Server, String> {
        let mut s = self.server.clone();
        if !self.defaults {
            let host = value(&self.host, cx);
            // Checks the host the same way as quick connect, without its user and port parts.
            let bracketed = if host.contains(':') { format!("[{host}]") } else { host.clone() };
            if host.contains(['@', '/', '[']) {
                return Err("Put only the server's name or address in Host.".into());
            }
            read_address(&bracketed)?;
            s.host = host;
        }
        s.port = port(&value(&self.port, cx), "The port")?;
        s.name = value(&self.name, cx);
        s.folder = clean_folder(&value(&self.folder, cx));
        s.username = value(&self.username, cx);
        s.password = self.password.read(cx)?;
        s.key = match self.key {
            1 if s.use_key => KeyChoice::Path(key_file(&value(&self.key_path, cx))?),
            // Not used now, so it need not be there yet.
            1 if !value(&self.key_path, cx).is_empty() => KeyChoice::Path(value(&self.key_path, cx).into()),
            _ => KeyChoice::Default,
        };
        s.key_passphrase = self.passphrase.read(cx)?;
        s.proxy = if self.proxy {
            let host = value(&self.proxy_host, cx);
            if host.is_empty() {
                return Err("Type the proxy's host.".into());
            }
            Some(Proxy {
                host,
                port: port(&value(&self.proxy_port, cx), "The proxy port")?,
                username: value(&self.proxy_user, cx),
                password: self.proxy_password.read(cx)?,
            })
        } else {
            None
        };
        Ok(s)
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let defaults = self.defaults;
        let saved = self.read(cx).and_then(|server| {
            Shared::change(cx, |store| {
                if defaults {
                    store.settings.server_defaults = Some(server);
                } else {
                    store.put_server(server);
                }
            })
        });
        match saved {
            Ok(()) => window.close_dialog(cx),
            Err(e) => self.error = Some(e),
        }
        cx.notify();
    }

    fn edit_tunnel(&mut self, index: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let tunnel = index.and_then(|i| self.server.tunnels.get(i)).cloned().unwrap_or_default();
        let this = cx.entity();
        let title = if index.is_some() { "Edit tunnel" } else { "Add tunnel" };
        tunnels::edit(title, tunnel, window, cx, move |tunnel: Tunnel, _, cx| {
            this.update(cx, |this, cx| {
                match index.and_then(|i| this.server.tunnels.get_mut(i)) {
                    Some(old) => *old = tunnel,
                    None => this.server.tunnels.push(tunnel),
                }
                cx.notify();
            });
        });
    }
}

/// A key path with a button that also takes care of .ppk files.
pub fn key_row(id: &'static str, input: &Entity<InputState>) -> impl IntoElement + use<> {
    let target = input.clone();
    line().child(div().flex_1().child(Input::new(input).small())).child(
        Button::new(id).small().outline().label("Browse...").on_click(move |_, window, cx| {
            let target = target.clone();
            super::keys::choose(window, cx, move |path, window, cx| {
                let path = path.display().to_string();
                target.update(cx, |input, cx| input.set_value(path, window, cx));
            });
        }),
    )
}

impl Render for ServerForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity();
        let store = &Shared::get(cx).store;
        let folders: Vec<_> = store.all_folders().into_iter().map(Into::into).collect();
        let themes: Vec<gpui_kit::SharedString> = std::iter::once("Use default".into())
            .chain(store.themes().into_iter().map(|t| t.name.into()))
            .collect();
        let default_key = match &store.settings.default_key {
            Some(path) => format!("The default key is {}.", path.display()),
            None => "No default key is set yet. You can choose one in Settings.".into(),
        };
        let small = |input: &Entity<InputState>| Input::new(input).small();
        let pick = |f: fn(&mut Self, usize)| {
            let this = this.clone();
            move |i: usize, _: &mut Window, cx: &mut App| {
                this.update(cx, |this, cx| {
                    f(this, i);
                    cx.notify();
                });
            }
        };

        let tick = |id: &'static str, label: &'static str, on: bool, f: fn(&mut Server) -> &mut bool| {
            let this = this.clone();
            Checkbox::new(id).label(label).checked(on).on_click(move |on: &bool, _, cx| {
                let on = *on;
                this.update(cx, |this, cx| {
                    *f(&mut this.server) = on;
                    cx.notify();
                });
            })
        };
        let port = div().w(px(80.)).child(small(&self.port));
        let top = column().pr_2();
        let mut form = if self.defaults {
            top.child(hint("Every new server starts with these. Servers you already saved do not change.", cx))
                .child(row("Port", port))
        } else {
            top.child(row(
                "Host",
                line()
                    .child(div().flex_1().child(small(&self.host)))
                    .child(div().text_sm().child("Port"))
                    .child(port),
            ))
            .child(row("Name", small(&self.name)))
        };
        form = form
            .child(row("Folder", {
                let (input, all) = (self.folder.clone(), folders.clone());
                line().child(div().flex_1().child(small(&self.folder))).when(!folders.is_empty(), |line| {
                    line.child(dropdown("folders", "Choose", folders, move |i, window, cx| {
                        input.update(cx, |input, cx| input.set_value(all[i].clone(), window, cx));
                    }))
                })
            }))
            .child(heading("Login"))
            .child(row("Username", small(&self.username)))
            .child(row("Password", self.password.draw("forget-password", |f: &mut Self| &mut f.password, cx)))
            .child(row(
                "",
                tick(
                    "fill-login",
                    "Fill in the username and password automatically",
                    self.server.fill_login,
                    |s| &mut s.fill_login,
                ),
            ))
            .when(!self.server.fill_login, |form| {
                form.child(row("", hint("They stay saved here, but you type them each time you connect.", cx)))
            })
            .child(row(
                "Private key",
                choices("key", &["Use default", "This key"], self.key, pick(|f, i| f.key = i)),
            ));
        form = match self.key {
            0 => form.child(row("", hint(default_key, cx))),
            1 => form.child(row("", key_row("browse-key", &self.key_path))).child(row(
                "Key passphrase",
                self.passphrase.draw("forget-passphrase", |f: &mut Self| &mut f.passphrase, cx),
            )),
            _ => form,
        };
        form = form
            .child(row(
                "",
                tick("use-key", "Use the private key automatically", self.server.use_key, |s| &mut s.use_key),
            ))
            .when(!self.server.use_key, |form| {
                form.child(row("", hint("It stays chosen here, but is not used to log in.", cx)))
            });

        let mut list = column().gap_1();
        for (i, tunnel) in self.server.tunnels.iter().enumerate() {
            list = list.child(
                line()
                    .text_sm()
                    .child(div().flex_1().truncate().child(tunnels::describe(tunnel)))
                    .child(Button::new(("edit-tunnel", i)).small().ghost().label("Edit").on_click(
                        cx.listener(move |this, _, window, cx| this.edit_tunnel(Some(i), window, cx)),
                    ))
                    .child(
                        Button::new(("drop-tunnel", i))
                            .small()
                            .ghost()
                            .icon(IconName::Close)
                            .tooltip("Remove")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.server.tunnels.remove(i);
                                cx.notify();
                            })),
                    ),
            );
        }
        form = form
            .child(heading("Connection"))
            .when(!self.defaults, |form| {
                form.child(row(
                    "Tunnels",
                    list.child(line().child(Button::new("new-tunnel").small().outline().label("Add tunnel").on_click(
                        cx.listener(|this, _, window, cx| this.edit_tunnel(None, window, cx)),
                    ))),
                ))
            })
            .child(row(
                "Post-quantum",
                choices(
                    "pq",
                    &["Use default", "Prefer", "Require", "Off"],
                    self.server.post_quantum.map_or(0, |m| m as usize + 1),
                    pick(|f, i| {
                        f.server.post_quantum =
                            [None, Some(PqMode::Prefer), Some(PqMode::Require), Some(PqMode::Off)][i];
                    }),
                ),
            ))
            .child(row(
                "Proxy",
                Checkbox::new("proxy").label("Connect through a SOCKS5 proxy").checked(self.proxy).on_click(
                    cx.listener(|this, on: &bool, _, cx| {
                        this.proxy = *on;
                        cx.notify();
                    }),
                ),
            ));
        if self.proxy {
            form = form
                .child(row(
                    "",
                    line()
                        .child(div().flex_1().child(small(&self.proxy_host)))
                        .child(":")
                        .child(div().w(px(80.)).child(small(&self.proxy_port))),
                ))
                .child(row("Proxy username", small(&self.proxy_user)))
                .child(row(
                    "Proxy password",
                    self.proxy_password.draw("forget-proxy", |f: &mut Self| &mut f.proxy_password, cx),
                ));
        }
        let names = themes.clone();
        let current: gpui_kit::SharedString = self.server.theme.clone().map_or("Use default".into(), Into::into);
        let form = form.child(heading("Look"))
            .child(row(
                "Colours",
                dropdown("theme", current, themes, move |i, _, cx| {
                    let name = (i > 0).then(|| names[i].to_string());
                    this.update(cx, |this, cx| {
                        this.server.theme = name;
                        cx.notify();
                    });
                }),
            ))
            ;
        let save = Button::new("save").primary().label("Save").on_click(
            cx.listener(|this, _, window, cx| this.save(window, cx)),
        );
        let footer = column()
            .children(self.error.clone().map(|e| problem(e, cx)))
            .child(
                buttons()
                    .when(self.defaults, |line| {
                        line.child(Button::new("reset").label("Reset").on_click(cx.listener(|this, _, window, cx| {
                            match Shared::change(cx, |store| store.settings.server_defaults = None) {
                                Ok(()) => window.close_dialog(cx),
                                Err(e) => this.error = Some(e),
                            }
                            cx.notify();
                        })))
                        .child(div().flex_1())
                    })
                    .child(cancel())
                    .child(save),
            );
        super::sheet(form, footer, window)
    }
}

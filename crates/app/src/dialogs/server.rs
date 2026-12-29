//! Adding and editing a saved server.

use std::{path::PathBuf, rc::Rc};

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
use shellhero_core::{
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
    /// The id of a stored key.
    stored: Option<String>,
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
    let (key, stored, path) = match &server.key {
        KeyChoice::Stored(id) => (1, Some(id.clone()), String::new()),
        KeyChoice::Path(p) => (2, None, p.display().to_string()),
        _ => (0, None, String::new()),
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
        stored,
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
        return Err("This is a PuTTY key (.ppk). Use Browse to add it.".into());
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
            // Checks the host like an address, but without the user and port parts.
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
            1 => match &self.stored {
                Some(id) if !s.use_key || Shared::get(cx).store.key(id).is_some() => KeyChoice::Stored(id.clone()),
                None if !s.use_key => KeyChoice::Default,
                _ => return Err("Choose one of the stored keys.".into()),
            },
            2 if s.use_key => KeyChoice::Path(key_file(&value(&self.key_path, cx))?),
            // Not used now, so it need not be there yet.
            2 if !value(&self.key_path, cx).is_empty() => KeyChoice::Path(value(&self.key_path, cx).into()),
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

/// A list of the stored keys.
pub fn stored_row(
    id: &'static str,
    chosen: Option<&String>,
    pick: impl Fn(String, &mut Window, &mut App) + 'static,
    cx: &App,
) -> gpui_kit::AnyElement {
    let store = &Shared::get(cx).store;
    if store.keys.is_empty() {
        return hint("There are none yet. Add them in the Keys tab.", cx).into_any_element();
    }
    let (ids, names): (Vec<_>, Vec<_>) = store.keys.iter().map(|k| (k.id.clone(), k.name.clone().into())).unzip();
    let current = chosen.and_then(|id| store.key(id)).map_or("Choose".into(), |k| k.name.clone());
    line().child(dropdown(id, current, names, move |i, window, cx| pick(ids[i].clone(), window, cx))).into_any_element()
}

/// A key path with a button. A .ppk cannot be used as it is, so it is stored instead.
pub fn key_row(
    id: &'static str,
    input: &Entity<InputState>,
    stored: impl Fn(String, &mut Window, &mut App) + 'static,
) -> gpui_kit::Div {
    let stored = Rc::new(stored);
    let target = input.clone();
    line().child(div().flex_1().child(Input::new(input).small())).child(
        Button::new(id).small().outline().label("Browse...").on_click(move |_, window, cx| {
            let (target, stored) = (target.clone(), stored.clone());
            super::pick_file(window, cx, move |path, window, cx| {
                if is_ppk(&path) {
                    return super::keys::add(path, false, Some(stored), window, cx);
                }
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
        let settings = &store.settings;
        let stored = settings.default_stored_key.as_ref().and_then(|id| store.key(id)).map(|k| k.name.clone());
        let default_key = match stored.or(settings.default_key.as_ref().map(|p| p.display().to_string())) {
            Some(name) => format!("The default key is {name}."),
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
        let top = column();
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
            .child(row(
                "Username",
                line()
                    .child(div().flex_1().child(small(&self.username)))
                    .child(tick("fill-username", "Auto fill", self.server.fill_username, |s| &mut s.fill_username)),
            ))
            .child(row(
                "Password",
                line()
                    .child(self.password.draw("forget-password", |f: &mut Self| &mut f.password, cx).flex_1())
                    .child(tick("fill-password", "Auto fill", self.server.fill_password, |s| &mut s.fill_password)),
            ))
            .child(row(
                "Private key",
                line()
                    .child(choices("key", &["Use default", "Stored key", "Key file"], self.key, pick(|f, i| f.key = i)))
                    .child(div().flex_1())
                    .child(tick("use-key", "Auto fill", self.server.use_key, |s| &mut s.use_key)),
            ));
        form = match self.key {
            0 => form.child(row("", hint(default_key, cx))),
            1 => {
                let this = this.clone();
                let pick = move |id, _: &mut Window, cx: &mut App| {
                    this.update(cx, |this: &mut Self, cx| {
                        this.stored = Some(id);
                        cx.notify();
                    });
                };
                form.child(row("", stored_row("stored-key", self.stored.as_ref(), pick, cx)))
            }
            2 => form.child(row("", key_row("browse-key", &self.key_path, {
                let this = this.clone();
                move |id, _, cx| {
                    this.update(cx, |this: &mut Self, cx| {
                        (this.key, this.stored) = (1, Some(id));
                        cx.notify();
                    });
                }
            }))).child(row(
                "Key passphrase",
                self.passphrase.draw("forget-passphrase", |f: &mut Self| &mut f.passphrase, cx),
            )),
            _ => form,
        };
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

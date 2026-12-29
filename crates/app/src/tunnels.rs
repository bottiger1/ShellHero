//! The tunnel panel of a tab, and the form for one tunnel.

use std::rc::Rc;

use gpui_kit::{
    App, Context, Entity, Render, SharedString, Window,
    component::{
        ActiveTheme as _, Disableable as _, IconName, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        input::{Input, InputState},
    },
    div, prelude::*, px,
};
use shellhero_core::{
    ssh::{Command, TunnelState, TunnelStatus},
    store::{Tunnel, TunnelKind},
};

use crate::{
    dialogs::{buttons, cancel, choices, column, hint, line, problem, row, text, value},
    shared::Shared,
    tab::{Status, TabView},
};

/// Such as "127.0.0.1:8080 → db:5432".
pub fn describe(t: &Tunnel) -> String {
    let host = |h: &str| if h.contains(':') { format!("[{h}]") } else { h.to_owned() };
    let listen = if t.listen_addr.is_empty() { "localhost".into() } else { host(&t.listen_addr) };
    let from = format!("{listen}:{}", t.listen_port);
    let to = format!("{}:{}", host(&t.target_host), t.target_port);
    match t.kind {
        TunnelKind::Local => format!("Local  {from} → {to}"),
        TunnelKind::Remote => format!("Remote  {from} on the server → {to}"),
        TunnelKind::Socks => format!("SOCKS  {from}"),
    }
}

/// "Tunnels: 2 on, 1 failed", or nothing when there are none.
pub fn summary(tunnels: &[TunnelStatus]) -> Option<String> {
    if tunnels.is_empty() {
        return None;
    }
    let count = |f: fn(&TunnelState) -> bool| tunnels.iter().filter(|t| f(&t.state)).count();
    let on = count(|s| *s == TunnelState::On);
    let failed = count(|s| matches!(s, TunnelState::Failed(_)));
    Some(match (on, failed) {
        (0, 0) => "Tunnels: off".into(),
        (on, 0) => format!("Tunnels: {on} on"),
        (on, failed) => format!("Tunnels: {on} on, {failed} failed"),
    })
}

/// "web  (Local 127.0.0.1:8080 → db:5432)", or only the second part.
pub fn named(t: &Tunnel) -> String {
    if t.description.is_empty() { describe(t) } else { format!("{}  ({})", t.description, describe(t)) }
}

/// One tunnel of an open tab, with its state and buttons.
pub fn live_row(tab: &Entity<TabView>, t: &TunnelStatus, cx: &App) -> gpui_kit::Div {
    let saved = Shared::get(cx).store.server(&tab.read(cx).server.id);
    let theme = cx.theme();
    let id = t.id;
    let on = t.state == TunnelState::On;
    let (color, state) = match &t.state {
        TunnelState::On => (theme.success, "Active".to_string()),
        TunnelState::Off => (theme.muted_foreground, "Not active".to_string()),
        TunnelState::Failed(why) => (theme.danger, format!("Failed: {why}")),
    };
    let trouble = t.last_error.clone().filter(|_| on);
    let is_saved = saved.is_some_and(|s| s.tunnels.contains(&t.tunnel));
    let (toggle, remove, save, tunnel) = (tab.clone(), tab.clone(), tab.clone(), t.tunnel.clone());
    line()
        .px_3()
        .py_1()
        .child(div().size_2().flex_none().rounded_full().bg(color))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_sm()
                .child(named(&t.tunnel))
                .child(div().text_color(color).child(state))
                .children(trouble.map(|e| div().text_color(theme.warning).child(format!("Last connection: {e}")))),
        )
        .when(saved.is_some() && !is_saved, |row| {
            row.child(Button::new(("save-tunnel", id)).small().ghost().label("Save to server").on_click(
                move |_, _, cx| {
                    let server = save.read(cx).server.id.clone();
                    let tunnel = tunnel.clone();
                    let result = Shared::change(cx, |store| {
                        if let Some(s) = store.servers.iter_mut().find(|s| s.id == server) {
                            s.tunnels.push(tunnel);
                        }
                    });
                    if let Err(e) = result {
                        crate::alert(&e, cx);
                    }
                },
            ))
        })
        .child(
            Button::new(("toggle-tunnel", id))
                .small()
                .outline()
                .label(if on { "Stop" } else { "Start" })
                .on_click(move |_, _, cx| {
                    toggle.read(cx).session(if on { Command::StopTunnel(id) } else { Command::StartTunnel(id) });
                }),
        )
        .child(
            Button::new(("remove-tunnel", id))
                .small()
                .ghost()
                .icon(IconName::Close)
                .tooltip("Remove from this tab")
                .on_click(move |_, _, cx| remove.read(cx).session(Command::RemoveTunnel(id))),
        )
}

/// The tunnels of one tab, below its terminal.
pub fn panel(tab: &Entity<TabView>, cx: &App) -> impl IntoElement + use<> {
    let view = tab.read(cx);
    let connected = matches!(view.status, Status::Connected { .. });
    let theme = cx.theme();
    let rows: Vec<_> = view.tunnels.iter().map(|t| live_row(tab, t, cx)).collect();
    let add = tab.clone();
    div()
        .flex_none()
        .max_h(px(240.))
        .flex()
        .flex_col()
        .border_t_1()
        .border_color(theme.border)
        .bg(theme.background)
        .child(
            line()
                .px_3()
                .py_1()
                .child(div().flex_1().font_weight(gpui_kit::FontWeight::SEMIBOLD).text_sm().child("Tunnels"))
                .child(Button::new("add-tunnel").small().outline().label("Add tunnel").disabled(!connected).on_click(
                    move |_, window, cx| {
                        let add = add.clone();
                        edit("Add tunnel", Tunnel::default(), window, cx, move |tunnel, _, cx| {
                            add.read(cx).session(Command::AddTunnel(tunnel));
                        });
                    },
                )),
        )
        .child(
            div()
                .id("tunnel-list")
                .flex_1()
                .overflow_y_scroll()
                .pb_2()
                .children(rows)
                .when(view.tunnels.is_empty(), |list| {
                    list.child(hint(
                        if connected { "This tab has no tunnels." } else { "Tunnels start when the tab is connected." },
                        cx,
                    ).px_3())
                }),
        )
}

type OnDone = Rc<dyn Fn(Tunnel, &mut Window, &mut App)>;

struct TunnelForm {
    tunnel: Tunnel,
    description: Entity<InputState>,
    listen_addr: Entity<InputState>,
    listen_port: Entity<InputState>,
    target_host: Entity<InputState>,
    target_port: Entity<InputState>,
    error: Option<SharedString>,
    done: OnDone,
}

pub fn edit(
    title: &'static str,
    tunnel: Tunnel,
    window: &mut Window,
    cx: &mut App,
    done: impl Fn(Tunnel, &mut Window, &mut App) + 'static,
) {
    let port = |p: u16| if p == 0 { String::new() } else { p.to_string() };
    let form = TunnelForm {
        description: text(&tunnel.description, "Optional", window, cx),
        listen_addr: text(&tunnel.listen_addr, "127.0.0.1", window, cx),
        listen_port: text(&port(tunnel.listen_port), "8080", window, cx),
        target_host: text(&tunnel.target_host, "localhost", window, cx),
        target_port: text(&port(tunnel.target_port), "80", window, cx),
        tunnel,
        error: None,
        done: Rc::new(done),
    };
    let form = cx.new(|_| form);
    crate::dialogs::show(title, 520., form, TunnelForm::accept, window, cx);
}

fn port(text: &str, name: &str) -> Result<u16, SharedString> {
    text.parse::<u16>()
        .ok()
        .filter(|p| *p > 0)
        .ok_or_else(|| format!("{name} must be a number from 1 to 65535.").into())
}

impl TunnelForm {
    fn read(&self, cx: &App) -> Result<Tunnel, SharedString> {
        let mut t = self.tunnel.clone();
        t.description = value(&self.description, cx);
        t.listen_addr = value(&self.listen_addr, cx);
        if t.listen_addr.is_empty() {
            t.listen_addr = Tunnel::default().listen_addr;
        }
        t.listen_port = port(&value(&self.listen_port, cx), "The listen port")?;
        if t.kind == TunnelKind::Socks {
            (t.target_host, t.target_port) = (String::new(), 0);
        } else {
            t.target_host = value(&self.target_host, cx);
            if t.target_host.is_empty() {
                t.target_host = "localhost".into();
            }
            t.target_port = port(&value(&self.target_port, cx), "The target port")?;
        }
        Ok(t)
    }

    fn accept(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.read(cx) {
            Ok(tunnel) => {
                window.close_dialog(cx);
                (self.done.clone())(tunnel, window, cx);
            }
            Err(e) => self.error = Some(e),
        }
        cx.notify();
    }
}

impl Render for TunnelForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        const KINDS: [TunnelKind; 3] = [TunnelKind::Local, TunnelKind::Remote, TunnelKind::Socks];
        let kind = self.tunnel.kind;
        let explain = match kind {
            TunnelKind::Local => "A port on this PC reaches something through the server.",
            TunnelKind::Remote => "A port on the server reaches something through this PC.",
            TunnelKind::Socks => "Programs on this PC can use this port as a SOCKS proxy that goes out through the server.",
        };
        let exposed = !matches!(
            value(&self.listen_addr, cx).as_str(),
            "" | "127.0.0.1" | "localhost" | "::1"
        );
        let this = cx.entity();
        let address = |host: &Entity<InputState>, port: &Entity<InputState>| {
            line()
                .child(div().flex_1().child(Input::new(host).small()))
                .child(":")
                .child(div().w(px(90.)).child(Input::new(port).small()))
        };
        column()
            .child(choices("tunnel-kind", &["Local", "Remote", "SOCKS"], kind as usize, move |i, _, cx| {
                this.update(cx, |this, cx| {
                    this.tunnel.kind = KINDS[i];
                    cx.notify();
                });
            }))
            .child(hint(explain, cx))
            .child(row("Listen on", address(&self.listen_addr, &self.listen_port)))
            .when(exposed, |form| {
                form.child(
                    div().text_sm().text_color(cx.theme().warning).child(
                        "Other computers may be able to use this port. Use 127.0.0.1 to keep it private.",
                    ),
                )
            })
            .when(kind != TunnelKind::Socks, |form| {
                form.child(row("Connect to", address(&self.target_host, &self.target_port)))
            })
            .child(row("Description", Input::new(&self.description).small()))
            .child(
                Checkbox::new("auto-start")
                    .label("Start when connecting")
                    .checked(self.tunnel.auto_start)
                    .on_click(cx.listener(|this, on: &bool, _, cx| {
                        this.tunnel.auto_start = *on;
                        cx.notify();
                    })),
            )
            .children(self.error.clone().map(|e| problem(e, cx)))
            .child(buttons().child(cancel()).child(
                Button::new("ok").primary().label("OK").on_click(cx.listener(|this, _, window, cx| {
                    this.accept(window, cx);
                })),
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptions() {
        let t = Tunnel { listen_port: 8080, target_host: "::1".into(), target_port: 80, ..Default::default() };
        assert_eq!(describe(&t), "Local  127.0.0.1:8080 → [::1]:80");
        let status = |state| TunnelStatus { id: 1, tunnel: t.clone(), state, last_error: None };
        assert_eq!(summary(&[]), None);
        assert_eq!(
            summary(&[status(TunnelState::On), status(TunnelState::Failed("x".into()))]).unwrap(),
            "Tunnels: 1 on, 1 failed"
        );
    }
}

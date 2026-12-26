//! The Tunnels tab: every tunnel of every server, and whether it is on.

use gpui_kit::{
    App, Entity, SharedString,
    component::{
        ActiveTheme as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        scroll::ScrollableElement as _,
    },
    assets::IconName as Lucide,
    div, prelude::*, px,
};
use sshtabs_core::{
    ssh::{Command, TunnelState, TunnelStatus},
    store::{Server, Tunnel},
};

use crate::{
    dialogs::{column, hint, line},
    shared::Shared,
    tab::{Status, TabView},
    tunnels::{live_row, named},
    workspace::{Workspace, label},
};

/// An open tab, as far as this page cares. `T` is the tab itself.
struct Open<T> {
    tab: T,
    title: String,
    server: Server,
    connected: bool,
    tunnels: Vec<TunnelStatus>,
}

struct Group<T> {
    title: String,
    server: Server,
    /// Nothing when the server has no tab.
    tab: Option<T>,
    connected: bool,
    live: Vec<TunnelStatus>,
    /// Saved with the server, but not in use by the tab.
    idle: Vec<Tunnel>,
}

/// Open tabs first, in their own order, then the servers without a tab by name.
fn groups<T>(tabs: Vec<Open<T>>, saved: &[Server]) -> Vec<Group<T>> {
    let mut rest: Vec<&Server> = saved.iter().filter(|s| tabs.iter().all(|t| t.server.id != s.id)).collect();
    rest.sort_by_key(|s| label(s).to_lowercase());
    let open = tabs.into_iter().map(|t| {
        // It may have been edited since the tab connected.
        let server = saved.iter().find(|s| s.id == t.server.id).cloned().unwrap_or(t.server);
        let mut idle = server.tunnels.clone();
        idle.retain(|i| t.tunnels.iter().all(|l| l.tunnel != *i));
        Group { title: t.title, server, tab: Some(t.tab), connected: t.connected, live: t.tunnels, idle }
    });
    let closed = rest.into_iter().map(|s| Group {
        title: label(s),
        server: s.clone(),
        tab: None,
        connected: false,
        live: Vec::new(),
        idle: s.tunnels.clone(),
    });
    open.chain(closed).filter(|g| !(g.live.is_empty() && g.idle.is_empty())).collect()
}

/// "2 active, 1 failed, 3 not active"
fn totals<T>(groups: &[Group<T>]) -> String {
    let live = || groups.iter().flat_map(|g| &g.live);
    let on = live().filter(|t| t.state == TunnelState::On).count();
    let failed = live().filter(|t| matches!(t.state, TunnelState::Failed(_))).count();
    let off = live().count() - on - failed + groups.iter().map(|g| g.idle.len()).sum::<usize>();
    let failed = if failed > 0 { format!("{failed} failed, ") } else { String::new() };
    format!("{on} active, {failed}{off} not active")
}

pub fn host_port(s: &Server) -> String {
    if s.host.contains(':') { format!("[{}]:{}", s.host, s.port) } else { format!("{}:{}", s.host, s.port) }
}

pub fn address(s: &Server) -> String {
    let user = if s.username.is_empty() { String::new() } else { format!("{}@", s.username) };
    let place = host_port(s);
    format!("{user}{}", place.strip_suffix(":22").unwrap_or(&place))
}

pub fn page(workspace: &Entity<Workspace>, tabs: Vec<Entity<TabView>>, cx: &App) -> impl IntoElement + use<> {
    let tabs = tabs
        .into_iter()
        .map(|tab| {
            let view = tab.read(cx);
            Open {
                title: view.title().to_string(),
                server: view.server.clone(),
                connected: matches!(view.status, Status::Connected { .. }),
                tunnels: view.tunnels.clone(),
                tab,
            }
        })
        .collect();
    let groups = groups(tabs, &Shared::get(cx).store.servers);
    let page = column().p_4().gap_4();
    if groups.is_empty() {
        return page.child(hint(
            "There are no tunnels yet. Add them to a server with Edit, or to a connected tab with the button at the bottom right.",
            cx,
        ));
    }
    let total = totals(&groups);
    let list = groups.into_iter().enumerate().map(|(i, g)| group(workspace, i, g, cx)).collect::<Vec<_>>();
    // The outer element keeps its height, so that the list inside can scroll.
    div().size_full().child(
        page.child(
            line()
                .gap_3()
                .child(div().text_lg().font_weight(gpui_kit::FontWeight::SEMIBOLD).child("Tunnels"))
                .child(hint(total, cx)),
        )
        .children(list)
        .overflow_y_scrollbar(),
    )
}

fn group(workspace: &Entity<Workspace>, i: usize, g: Group<Entity<TabView>>, cx: &App) -> impl IntoElement + use<> {
    let theme = cx.theme();
    let (state, color) = match &g.tab {
        Some(_) if g.connected => ("Connected", theme.success),
        Some(tab) if tab.read(cx).is_open() => ("Connecting...", theme.warning),
        _ => ("Not connected", theme.muted_foreground),
    };
    let this = workspace.clone();
    let action = match &g.tab {
        Some(tab) => {
            let tab = tab.clone();
            Button::new("show").small().ghost().label("Show tab").on_click(move |_, window, cx| {
                this.update(cx, |this, cx| this.show(&tab, window, cx));
            })
        }
        None => {
            let id = g.server.id.clone();
            Button::new("connect").small().outline().label("Connect").on_click(move |_, window, cx| {
                this.update(cx, |this, cx| this.open_saved(&id, false, window, cx));
            })
        }
    };
    let again = g.tab.clone().filter(|tab| !tab.read(cx).is_open()).map(|tab| {
        Button::new("reconnect").small().outline().label("Reconnect").on_click(move |_, _, cx| {
            tab.update(cx, |tab, cx| tab.connect(cx));
        })
    });
    let live = g.live.iter().filter_map(|t| g.tab.as_ref().map(|tab| live_row(tab, t, cx))).collect::<Vec<_>>();
    let idle = g.idle.into_iter().enumerate().map(|(n, t)| {
        let text = named(&t);
        let start = g.tab.clone().filter(|_| g.connected).map(|tab| {
            Button::new(("start", n)).small().outline().label("Start").on_click(move |_, _, cx| {
                tab.read(cx).session(Command::AddTunnel(t.clone()));
            })
        });
        line()
            .px_3()
            .py_1()
            .child(div().size_2().flex_none().rounded_full().border_1().border_color(theme.muted_foreground))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_sm()
                    .child(text)
                    .child(div().text_color(theme.muted_foreground).child("Not active")),
            )
            .children(start)
    });
    div()
        .id(("server", i))
        .flex_none()
        .rounded_md()
        .border_1()
        .border_color(theme.border)
        .child(
            line()
                .px_3()
                .py_1p5()
                .bg(theme.secondary)
                .text_sm()
                .child(Icon::new(Lucide::Server).small().text_color(theme.muted_foreground))
                .child(div().font_weight(gpui_kit::FontWeight::SEMIBOLD).child(SharedString::from(g.title)))
                .child(div().flex_1().min_w_0().truncate().text_color(theme.muted_foreground).child(address(&g.server)))
                .child(div().size_2().flex_none().rounded_full().bg(color))
                .child(div().min_w(px(90.)).child(state))
                .children(again)
                .child(action),
        )
        .children(live)
        .children(idle)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tunnel(port: u16) -> Tunnel {
        Tunnel { listen_port: port, target_host: "h".into(), target_port: 1, ..Default::default() }
    }

    fn server(id: &str, ports: &[u16]) -> Server {
        Server {
            id: id.into(),
            name: id.into(),
            tunnels: ports.iter().map(|p| tunnel(*p)).collect(),
            ..Default::default()
        }
    }

    fn open(n: u8, server: Server, live: &[(u16, TunnelState)]) -> Open<u8> {
        let tunnels = live
            .iter()
            .map(|(p, s)| TunnelStatus { id: 1, tunnel: tunnel(*p), state: s.clone(), last_error: None })
            .collect();
        Open { tab: n, title: format!("tab {n}"), server, connected: !live.is_empty(), tunnels }
    }

    #[test]
    fn addresses() {
        let at = |host: &str, port| Server { host: host.into(), port, username: "me".into(), ..Default::default() };
        assert_eq!(host_port(&at("10.0.0.1", 22)), "10.0.0.1:22");
        assert_eq!(host_port(&at("::1", 2222)), "[::1]:2222");
        assert_eq!(address(&at("10.0.0.1", 22)), "me@10.0.0.1");
        assert_eq!(address(&at("::1", 22)), "me@[::1]");
        assert_eq!(address(&at("10.0.0.1", 2222)), "me@10.0.0.1:2222");
    }

    #[test]
    fn every_tunnel_is_listed_once_per_tab() {
        let saved = [server("web", &[1, 2]), server("Zeta", &[3]), server("alpha", &[4]), server("none", &[])];
        let tabs = vec![
            // 9 was added in the tab only. 2 was saved after connecting.
            open(1, server("web", &[1]), &[(1, TunnelState::On), (9, TunnelState::Failed("x".into()))]),
            open(2, server("web", &[1, 2]), &[]),
            open(3, server("none", &[]), &[]),
        ];
        let all = groups(tabs, &saved);
        let shown: Vec<_> = all
            .iter()
            .map(|g| {
                let ports = |t: &mut dyn Iterator<Item = u16>| t.collect::<Vec<_>>();
                let live = ports(&mut g.live.iter().map(|t| t.tunnel.listen_port));
                (g.title.as_str(), g.tab, live, ports(&mut g.idle.iter().map(|t| t.listen_port)))
            })
            .collect();
        assert_eq!(
            shown,
            [
                ("tab 1", Some(1), vec![1, 9], vec![2]),
                ("tab 2", Some(2), vec![], vec![1, 2]),
                ("alpha", None, vec![], vec![4]),
                ("Zeta", None, vec![], vec![3]),
            ]
        );
        assert_eq!(totals(&all), "1 active, 1 failed, 5 not active");
    }
}

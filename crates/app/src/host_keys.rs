//! The tab with the servers' keys the user has accepted.

use std::collections::HashSet;

use gpui_kit::{
    App, Context, Div, Entity, Render, SharedString, Subscription, UniformListScrollHandle, Window,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        input::{Input, InputEvent, InputState},
        menu::{DropdownMenu as _, PopupMenuItem},
        scroll::ScrollableElement as _,
        tooltip::Tooltip,
    },
    div, prelude::*, px, uniform_list,
};
use shellhero_core::{
    ssh::known_hosts::{HostKey, host_name, now},
    store::Server,
};

use crate::{
    dialogs::{self, column, hint, line},
    icons::{Art, ArtButton as _},
    shared::Shared,
};

fn days(n: u64) -> String {
    match n {
        1 => "1 day".into(),
        0..60 => format!("{n} days"),
        60..730 => format!("{} months", n / 30),
        _ => format!("{} years", n / 365),
    }
}

/// Such as "3 days ago".
fn last_used(key: &HostKey, now: u64) -> String {
    match (key.used, key.idle_days(now)) {
        (Some(_), 0) => "Today".into(),
        (Some(_), n) => format!("{} ago", days(n)),
        (None, 0) => "Not known".into(),
        (None, n) => format!("Not for {}", days(n)),
    }
}

/// How long a key can be unused, to choose from.
const IDLE: [(u64, &str); 4] = [(30, "30 days"), (90, "90 days"), (180, "6 months"), (365, "a year")];

#[derive(Clone)]
struct Row {
    id: Id,
    /// The saved servers this key is for, by name.
    servers: String,
    kind: String,
    fingerprint: String,
    last_used: String,
    idle_days: u64,
    revoked: bool,
}

/// A host and its key.
type Id = (String, String);

fn id(key: &HostKey) -> Id {
    (key.host.clone(), key.key.clone())
}

impl Row {
    fn new(key: HostKey, saved: &[Server], now: u64) -> Self {
        let names: Vec<_> = saved
            .iter()
            .filter(|s| host_name(s.host.trim(), s.port) == key.host)
            .map(|s| if s.name.is_empty() { s.host.as_str() } else { s.name.as_str() })
            .collect();
        Self {
            id: id(&key),
            servers: names.join(", "),
            kind: key.kind().into(),
            fingerprint: key.fingerprint(),
            last_used: last_used(&key, now),
            idle_days: key.idle_days(now),
            revoked: key.revoked,
        }
    }

    fn host(&self) -> String {
        format!("{}{}", self.id.0, if self.revoked { " (revoked)" } else { "" })
    }

    // Cleaning up must not make a revoked key acceptable again.
    fn not_saved(&self) -> bool {
        self.servers.is_empty() && !self.revoked
    }

    fn idle(&self, days: u64) -> bool {
        self.idle_days >= days && !self.revoked
    }

    fn matches(&self, search: &str) -> bool {
        let text = format!("{} {} {} {}", self.host(), self.servers, self.kind, self.fingerprint);
        let text = text.to_lowercase();
        search.to_lowercase().split_whitespace().all(|word| text.contains(word))
    }
}

pub struct HostKeys {
    rows: Vec<Row>,
    selected: HashSet<Id>,
    search: Entity<InputState>,
    scroll: UniformListScrollHandle,
    _typed: Subscription,
}

impl HostKeys {
    fn search_field(text: &str, window: &mut Window, cx: &mut Context<Self>) -> (Entity<InputState>, Subscription) {
        let search = dialogs::text(text, "Search", window, cx);
        let typed = cx.subscribe(&search, |_, _, e: &InputEvent, cx| {
            if let InputEvent::Change = e {
                cx.notify();
            }
        });
        (search, typed)
    }

    /// Goes on in another window. Text fields belong to the window they were made in.
    pub fn move_to(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.search.read(cx).value();
        (self.search, self._typed) = Self::search_field(&text, window, cx);
        cx.notify();
    }

    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (search, typed) = Self::search_field("", window, cx);
        let mut this = Self {
            rows: Vec::new(),
            selected: HashSet::new(),
            search,
            scroll: UniformListScrollHandle::new(),
            _typed: typed,
        };
        this.reload(cx);
        this
    }

    /// Shows what is on record now. Connecting adds to it.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let (store, now) = (&Shared::get(cx).store, now());
        self.rows = store.known_hosts.all().into_iter().map(|key| Row::new(key, &store.servers, now)).collect();
        self.rows.sort_by_cached_key(Row::host);
        let there: HashSet<_> = self.rows.iter().map(|r| &r.id).collect();
        self.selected.retain(|id| there.contains(id));
        cx.notify();
    }

    pub fn take_focus(&self, window: &mut Window, cx: &mut App) {
        self.search.update(cx, |search, cx| search.focus(window, cx));
    }

    fn visible(&self, cx: &App) -> Vec<Row> {
        let search = self.search.read(cx).value();
        self.rows.iter().filter(|r| r.matches(&search)).cloned().collect()
    }

    fn remove(&self, ids: HashSet<Id>, title: String, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity();
        let text = "You are asked again the next time you connect.";
        dialogs::confirm(title, text, "Remove", window, cx, move |_, cx| {
            let done = Shared::change(cx, |store| store.known_hosts.retain(|key| !ids.contains(&id(key))));
            this.update(cx, |this, cx| this.reload(cx));
            if let Err(e) = done {
                crate::alert(&e, cx);
            }
        });
    }
}

/// The columns, the same for the heading and every row.
fn cells(first: impl IntoElement, texts: [SharedString; 4], fingerprint: impl IntoElement, last: impl IntoElement) -> Div {
    let [hosts, servers, used, kind] = texts;
    let cell = |text| div().min_w_0().truncate().child(text);
    line()
        .h(px(30.))
        .w_full()
        .px_2()
        .gap_3()
        .child(div().w(px(20.)).flex_none().child(first))
        .child(cell(hosts).flex_1())
        .child(cell(servers).flex_1())
        .child(cell(used).w(px(135.)).flex_none())
        .child(cell(kind).w(px(130.)).flex_none())
        .child(div().flex_1().min_w_0().child(fingerprint))
        // Room for the scrollbar too.
        .child(div().w(px(40.)).flex_none().child(last))
}

impl Render for HostKeys {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.visible(cx);
        let those = |label: String, belongs: &dyn Fn(&Row) -> bool| {
            let lines: HashSet<_> = rows.iter().filter(|r| belongs(r)).map(|r| r.id.clone()).collect();
            (format!("{label} ({})", lines.len()), lines)
        };
        let mut groups = vec![those("Not saved".into(), &Row::not_saved)];
        groups.extend(IDLE.map(|(days, name)| those(format!("Not used for {name}"), &|r| r.idle(days))));
        let form = cx.entity();
        // What the search hides is never removed.
        let chosen: HashSet<_> =
            rows.iter().map(|r| &r.id).filter(|l| self.selected.contains(*l)).cloned().collect();
        let count = chosen.len();
        let top = line()
            .child(div().flex_1().min_w_0().child(
                Input::new(&self.search).small().prefix(Art::Search.draw()).cleanable(true),
            ))
            .child(
                Button::new("select").small().outline().label("Select").dropdown_caret(true).dropdown_menu(
                    move |menu, _, _| {
                        groups.iter().cloned().fold(menu, |menu, (label, lines)| {
                            let form = form.clone();
                            menu.item(PopupMenuItem::new(label).disabled(lines.is_empty()).on_click(move |_, _, cx| {
                                form.update(cx, |this, cx| {
                                    this.selected = lines.clone();
                                    cx.notify();
                                });
                            }))
                        })
                    },
                ),
            )
            .child(
                Button::new("remove")
                    .small()
                    .danger()
                    .label(if count == 0 { "Remove selected".into() } else { format!("Remove selected ({count})") })
                    .disabled(count == 0)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let title = if count == 1 { "Remove 1 host key?".into() } else { format!("Remove {count} host keys?") };
                        this.remove(chosen.clone(), title, window, cx);
                    })),
            );

        let every = !rows.is_empty() && count == rows.len();
        let lines: Vec<_> = rows.iter().map(|r| r.id.clone()).collect();
        let heading = cells(
            Checkbox::new("every").checked(every).disabled(rows.is_empty()).on_click(cx.listener(move |this, on, _, cx| {
                this.selected = if *on { lines.iter().cloned().collect() } else { HashSet::new() };
                cx.notify();
            })),
            ["Host", "Saved server", "Last used", "Type"].map(Into::into),
            "Fingerprint",
            div(),
        )
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .border_b_1()
        .border_color(cx.theme().border);

        let empty = if self.rows.is_empty() {
            Some("No host keys yet.")
        } else {
            rows.is_empty().then_some("Nothing found.")
        };
        let this = cx.entity();
        let list = uniform_list("host-keys", rows.len(), move |range, _, cx| {
            range.map(|i| this.update(cx, |this, cx| this.render_row(i, &rows[i], cx))).collect()
        })
        .track_scroll(&self.scroll)
        .size_full();
        column().size_full().p_2().gap_2().child(top).child(heading).map(|page| match empty {
            Some(text) => page.child(hint(text, cx).px_2()),
            None => page.child(
                div().relative().flex_1().min_h_0().child(list).vertical_scrollbar(&self.scroll),
            ),
        })
    }
}

impl HostKeys {
    fn render_row(&self, i: usize, row: &Row, cx: &mut Context<Self>) -> Div {
        let fingerprint = SharedString::from(row.fingerprint.clone());
        let (pick, remove, hosts) = (row.id.clone(), row.id.clone(), row.host());
        cells(
            Checkbox::new(("pick", i)).checked(self.selected.contains(&pick)).on_click(cx.listener(move |this, on, _, cx| {
                if *on {
                    this.selected.insert(pick.clone());
                } else {
                    this.selected.remove(&pick);
                }
                cx.notify();
            })),
            [hosts.clone(), row.servers.clone(), row.last_used.clone(), row.kind.clone()].map(Into::into),
            div()
                .id(("fingerprint", i))
                .truncate()
                .child(fingerprint.clone())
                .tooltip(move |window, cx| Tooltip::new(fingerprint.clone()).build(window, cx)),
            Button::new(("remove", i)).ghost().xsmall().art(Art::Delete.draw(), true).tooltip("Remove").on_click(
                cx.listener(move |this, _, window, cx| {
                    let title = format!("Remove the host key of {hosts}?");
                    this.remove(HashSet::from([remove.clone()]), title, window, cx);
                }),
            ),
        )
        .hover(|s| s.bg(cx.theme().list_hover))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u64 = 24 * 60 * 60;

    #[test]
    fn last_use_is_described() {
        let say = |used: Option<u64>, now| {
            last_used(&HostKey { used: used.map(|d| d * DAY), ..Default::default() }, now * DAY)
        };
        assert_eq!([say(Some(5), 5), say(Some(4), 5), say(Some(5), 95)], ["Today", "1 day ago", "3 months ago"]);
        assert_eq!([say(None, 0), say(None, 40)], ["Not known", "Not for 40 days"]);
    }

    #[test]
    fn cleaning_up_finds_the_right_keys() {
        let saved = [Server { name: "Mine".into(), host: "Box".into(), port: 22, ..Default::default() }];
        // Used 0, 100, 200, 300 days ago.
        let rows: Vec<_> = ["box", "[box]:2222", "gone", "bad"]
            .iter()
            .enumerate()
            .map(|(i, host)| HostKey {
                host: host.to_string(),
                key: "ssh-ed25519 x".into(),
                revoked: i == 3,
                used: Some((500 - 100 * i as u64) * DAY),
                ..Default::default()
            })
            .map(|key| Row::new(key, &saved, 500 * DAY))
            .collect();
        assert_eq!(rows[0].servers, "Mine");
        let find = |f: &dyn Fn(&Row) -> bool| rows.iter().filter(|r| f(r)).map(Row::host).collect::<Vec<_>>();
        assert_eq!(find(&Row::not_saved), ["[box]:2222", "gone"]);
        assert_eq!(find(&|r| r.idle(100)), ["[box]:2222", "gone"]);
        assert_eq!(find(&|r| r.idle(180)), ["gone"]);
        assert!(rows[0].matches("mine ED25519") && !rows[0].matches("gone"));
    }
}

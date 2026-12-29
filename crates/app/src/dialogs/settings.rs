//! Settings for the whole app.

use gpui_kit::{
    App, Bounds, Context, Entity, Render, SharedString, Subscription, Window, canvas,
    component::{
        ActiveTheme as _, Selectable as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputState},
    },
    div, point, prelude::*, px,
};
use shellhero_core::{
    APP_NAME,
    ssh::sftp::MOST_AT_ONCE,
    store::{Drawing, PqMode, Settings, Theme},
    term::{Frame, MAX_HISTORY_BYTES, Term, history_bytes, most_history_lines},
};

use super::{
    SecretField, buttons, cancel, choices, column, dropdown, hint, line, problem, row,
    server::{key_file, key_row, stored_row}, text, themes::ThemeEditor, value,
};
use crate::{
    hotkeys::COMMANDS,
    shared::Shared,
    terminal_view::{Painter, hsla},
};

/// Fonts whose letters all have the same width, of those installed.
const FONTS: [&str; 16] = [
    "Consolas", "Cascadia Mono", "Cascadia Code", "Courier New", "DejaVu Sans Mono", "Fira Code", "Fira Mono",
    "Hack", "IBM Plex Mono", "Inconsolata", "Iosevka", "JetBrains Mono", "Lucida Console", "Roboto Mono",
    "Source Code Pro", "Ubuntu Mono",
];

const PAGES: [&str; 7] = ["Login", "Servers", "Connection", "Appearance", "Drawing", "Files", "Hotkeys"];
const LOGIN: usize = 0;
const SERVERS: usize = 1;
const CONNECTION: usize = 2;
const APPEARANCE: usize = 3;
const DRAWING: usize = 4;
const FILES: usize = 5;
const HOTKEYS: usize = 6;

struct SettingsForm {
    page: usize,
    settings: Settings,
    /// Nothing, a stored key or a file.
    key_from: usize,
    key: Entity<InputState>,
    passphrase: SecretField,
    font: Entity<InputState>,
    font_size: Entity<InputState>,
    scrollback: Entity<InputState>,
    keepalive: Entity<InputState>,
    screen: Entity<InputState>,
    background: Entity<InputState>,
    battery: Entity<InputState>,
    editor: Entity<InputState>,
    speed: Entity<InputState>,
    at_once: Entity<InputState>,
    themes: Entity<ThemeEditor>,
    preview: Option<(Theme, Box<Frame>)>,
    painter: Option<(String, f32, Painter)>,
    /// The hotkey that is being changed, by its place, while the next keys are caught.
    catching: Option<(usize, Subscription)>,
    error: Option<String>,
}

/// What the font preview shows: easily confused characters, boxes, bold and colours.
const SAMPLE: &str = "\x1b[?25l\x1b[32mme@web-1\x1b[0m:\x1b[34m~/site\x1b[0m$ ls -la\r\n\
    drwxr-xr-x  2 me me 4096 \x1b[1;34mimages\x1b[0m\r\n\
    0O 1lI| 5S 8B {}[]() <= != => -> \x1b[1mbold\x1b[0m \x1b[3mitalic\x1b[0m\r\n\
    ┌──────┬──────┐ \x1b[31mred \x1b[33myellow \x1b[36mcyan\x1b[0m\r\n\
    └──────┴──────┘ äöü ñ ß € █▓▒░";
const SAMPLE_ROWS: u16 = 5;

pub fn open(window: &mut Window, cx: &mut App) {
    let s = Shared::settings(cx).clone();
    let limit = |v: Option<u32>| v.map(|v| v.to_string()).unwrap_or_default();
    let key = s.default_key.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
    let editor = s.editor.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
    let form = SettingsForm {
        page: LOGIN,
        editor: text(&editor, "Path to a program", window, cx),
        speed: text(&limit((s.speed_limit > 0).then_some(s.speed_limit)), "No limit", window, cx),
        at_once: text(&s.copy_at_once.to_string(), "8", window, cx),
        key_from: if s.default_stored_key.is_some() { 1 } else if s.default_key.is_some() { 2 } else { 0 },
        key: text(&key, "Path to an OpenSSH private key", window, cx),
        passphrase: SecretField::new(s.default_key_passphrase.clone(), window, cx),
        font: text(&s.font, "Consolas", window, cx),
        font_size: text(&s.font_size.to_string(), "11", window, cx),
        scrollback: text(&s.scrollback.to_string(), "10000", window, cx),
        keepalive: text(&s.keepalive_seconds.to_string(), "30", window, cx),
        screen: text(&limit(s.frame_limits.screen), "Match screen", window, cx),
        background: text(&limit(s.frame_limits.background), "No extra limit", window, cx),
        battery: text(&limit(s.frame_limits.battery), "No extra limit", window, cx),
        settings: s,
        themes: cx.new(|cx| ThemeEditor::new(window, cx)),
        preview: None,
        painter: None,
        catching: None,
        error: None,
    };
    let form = cx.new(|cx| {
        cx.observe(&form.themes, |_, _, cx| cx.notify()).detach();
        form
    });
    super::show("Settings", 860., form, SettingsForm::save, window, cx);
}

/// Reads a number in a range, naming the field when it does not fit.
fn number<T>(text: &str, name: &str, from: T, to: T) -> Result<T, String>
where
    T: std::str::FromStr + PartialOrd + std::fmt::Display,
{
    text.parse().ok().filter(|n| *n >= from && *n <= to).ok_or_else(|| format!("{name} must be from {from} to {to}."))
}

fn limit(text: &str, name: &str) -> Result<Option<u32>, String> {
    if text.is_empty() { Ok(None) } else { number(text, name, 1, 1000).map(Some) }
}

/// In KB per second. Zero is no limit.
pub fn speed_limit(text: &str) -> Result<u32, String> {
    if text.is_empty() { Ok(0) } else { number(text, "The speed limit", 1, 10_000_000) }
}

impl SettingsForm {
    /// Fails with the page that has the problem, and what it is.
    fn read(&self, cx: &App) -> Result<Settings, (usize, String)> {
        let mut s = self.settings.clone();
        let on = |page| move |e| (page, e);
        match self.key_from {
            0 => (s.default_stored_key, s.default_key) = (None, None),
            1 => {
                if s.default_stored_key.as_ref().is_none_or(|id| Shared::get(cx).store.key(id).is_none()) {
                    return Err((LOGIN, "Choose one of the stored keys.".into()));
                }
                s.default_key = None;
            }
            _ => {
                s.default_stored_key = None;
                s.default_key = Some(key_file(&value(&self.key, cx)).map_err(on(LOGIN))?);
            }
        }
        s.default_key_passphrase = self.passphrase.read(cx).map_err(on(LOGIN))?;
        s.keepalive_seconds = number(&value(&self.keepalive, cx), "The keepalive", 0, 3600).map_err(on(CONNECTION))?;
        let font = value(&self.font, cx);
        s.font = if font.is_empty() { Settings::default().font } else { font };
        s.font_size = number(&value(&self.font_size, cx), "The font size", 5., 72.).map_err(on(APPEARANCE))?;
        s.scrollback = number(&value(&self.scrollback, cx), "The scrollback", 0, 1_000_000).map_err(on(APPEARANCE))?;
        self.themes.read(cx).check().map_err(on(APPEARANCE))?;
        let limit = |input, name| limit(&value(input, cx), name).map_err(on(DRAWING));
        s.frame_limits.screen = limit(&self.screen, "The frame limit")?;
        s.frame_limits.background = limit(&self.background, "The background limit")?;
        s.frame_limits.battery = limit(&self.battery, "The battery limit")?;
        s.speed_limit = speed_limit(&value(&self.speed, cx)).map_err(on(FILES))?;
        s.copy_at_once = number(&value(&self.at_once, cx), "The number of files to copy at once", 1, MOST_AT_ONCE).map_err(on(FILES))?;
        // Copied from Explorer it has quotes.
        let editor = value(&self.editor, cx).trim_matches('"').to_owned();
        if !editor.is_empty() && !std::path::Path::new(&editor).is_file() {
            return Err((FILES, "The editor was not found.".into()));
        }
        s.editor = (!editor.is_empty()).then(|| editor.into());
        Ok(s)
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let result = self.read(cx).and_then(|new| {
            let themes = self.themes.clone();
            let themes = themes.read(cx).edits();
            Shared::change(cx, |store| {
                // These are changed in their own windows, which may have been used meanwhile.
                let old = &store.settings;
                let (rejected_methods, server_defaults) = (old.rejected_methods.clone(), old.server_defaults.clone());
                let (bookmarks, file_list) = (old.bookmarks.clone(), old.file_list.clone());
                let (collapsed, open_tabs) = (old.collapsed.clone(), old.open_tabs.clone());
                store.settings = Settings { rejected_methods, server_defaults, bookmarks, file_list, collapsed, open_tabs, ..new };
                themes.save(store);
            })
            .map_err(|e| (self.page, e))
        });
        match result {
            Ok(()) => window.close_dialog(cx),
            Err((page, e)) => (self.page, self.error) = (page, Some(e)),
        }
        cx.notify();
    }

    /// The next keys are for this command, whatever they do otherwise.
    fn catch(&mut self, i: usize, cx: &mut Context<Self>) {
        self.error = None;
        let this = cx.weak_entity();
        let keys = cx.intercept_keystrokes(move |e, _, cx| {
            cx.stop_propagation();
            let _ = this.update(cx, |this, cx| {
                this.error = match e.keystroke.key.as_str() {
                    "escape" if !e.keystroke.modifiers.modified() => None,
                    _ => COMMANDS[i].change(&e.keystroke, &mut this.settings.hotkeys).err(),
                };
                if this.error.is_none() {
                    this.catching = None;
                }
                cx.notify();
            });
        });
        self.catching = Some((i, keys));
        cx.notify();
    }

    fn render_hotkeys(&self, cx: &mut Context<Self>) -> gpui_kit::Div {
        let changed = &self.settings.hotkeys;
        column().gap_2().children(COMMANDS.iter().enumerate().map(|(i, command)| {
            let catching = self.catching.as_ref().is_some_and(|c| c.0 == i);
            let shown = command.shown(changed);
            let text = if catching { "Press the keys...".into() } else { shown.clone().unwrap_or_else(|| "None".into()) };
            let button = |id, label: &'static str| Button::new((id, i)).small().ghost().label(label);
            row(
                command.label,
                line()
                    .child(Button::new(("hotkey", i)).small().outline().w(px(180.)).label(text).selected(catching).on_click(
                        cx.listener(move |this, _, _, cx| match this.catching.take() {
                            Some((old, _)) if old == i => cx.notify(),
                            _ => this.catch(i, cx),
                        }),
                    ))
                    .when(shown.is_some(), |line| {
                        line.child(button("no-hotkey", "Remove").on_click(cx.listener(move |this, _, _, cx| {
                            (this.catching, this.error) = (None, None);
                            this.settings.hotkeys.insert(COMMANDS[i].id.into(), String::new());
                            cx.notify();
                        })))
                    })
                    .when(command.is_changed(changed), |line| {
                        line.child(button("usual-hotkey", "Reset").on_click(cx.listener(move |this, _, _, cx| {
                            this.catching = None;
                            this.error = COMMANDS[i].reset(&mut this.settings.hotkeys).err();
                            cx.notify();
                        })))
                    }),
            )
        }))
    }

    /// Draws the sample the way a terminal would. Nothing while the size makes no sense.
    fn font_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<gpui_kit::Div> {
        let typed = value(&self.font, cx);
        let family = if typed.is_empty() { Settings::default().font } else { typed };
        let points = number(&value(&self.font_size, cx), "", 5., 72.).ok()?;
        let fresh = |(f, p, painter): &(String, f32, Painter)| *f == family && *p == points && !painter.is_stale(window);
        if !self.painter.as_ref().is_some_and(fresh) {
            self.painter = Some((family.clone(), points, Painter::new(family.clone(), points, window)));
        }
        let theme = self.themes.read(cx).theme().clone();
        if self.preview.as_ref().is_none_or(|(t, _)| *t != theme) {
            let mut term = Term::new(60, SAMPLE_ROWS, 0).ok()?;
            term.set_theme(&theme).ok()?;
            term.write(SAMPLE.as_bytes());
            self.preview = Some((theme.clone(), Box::new(term.frame().ok()?)));
        }
        let cell = self.painter.as_ref()?.2.cell;
        let installed = cx.text_system().all_font_names().iter().any(|n| n.eq_ignore_ascii_case(&family));
        let this = cx.entity();
        let sample = canvas(
            |_, _, _| (),
            move |area, (), window, cx| {
                this.update(cx, |this, cx| {
                    if let (Some((_, frame)), Some((_, _, painter))) = (&this.preview, &mut this.painter) {
                        let area = Bounds::new(area.origin + point(px(10.), px(8.)), area.size);
                        painter.paint(frame, area, false, None, window, cx);
                    }
                });
            },
        );
        Some(
            column()
                .gap_1()
                .child(
                    div()
                        .h((cell.height * f32::from(SAMPLE_ROWS) + px(16.)).min(px(240.)))
                        .rounded_md()
                        .overflow_hidden()
                        .border_1()
                        .border_color(cx.theme().border)
                        .bg(hsla(theme.background))
                        .child(sample.size_full()),
                )
                .when(!installed, |d| {
                    d.child(div().text_sm().text_color(cx.theme().warning).child(format!(
                        "{family} is not installed on this PC, so another font is shown instead."
                    )))
                }),
        )
    }

    /// How much memory the scrollback would take in a window as wide as this one.
    fn memory_use(&self, window: &Window, cx: &App) -> Option<String> {
        let lines = number(&value(&self.scrollback, cx), "", 0, 1_000_000).ok()?;
        let cell = f32::from(self.painter.as_ref()?.2.cell.width);
        let cols = (f32::from(window.viewport_size().width) / cell).clamp(20., 1000.) as u16;
        Some(memory_text(cols, lines))
    }

    fn limit_row(
        &self,
        id: &'static str,
        label: &'static str,
        input: &Entity<InputState>,
        none: &'static str,
        rates: &'static [&'static str],
    ) -> impl IntoElement + use<> {
        let options: Vec<SharedString> =
            std::iter::once(none).chain(rates.iter().copied()).map(Into::into).collect();
        let target = input.clone();
        row(
            label,
            line()
                .child(div().w(px(150.)).child(Input::new(input).small()))
                .child(div().text_sm().child("frames per second"))
                .child(dropdown(id, "Choose", options, move |i, window, cx| {
                    let text = if i == 0 { "" } else { rates[i - 1] };
                    target.update(cx, |input, cx| input.set_value(text, window, cx));
                })),
        )
    }
}

fn memory_text(cols: u16, lines: usize) -> String {
    let bytes = history_bytes(cols, lines);
    let mb = |b: usize| b.div_ceil(1 << 20);
    if bytes >= MAX_HISTORY_BYTES {
        let most = most_history_lines(cols) / 1000 * 1000;
        return format!(
            "About {} MB of memory for each tab once full. That is the most a tab may use, so at {cols} columns only the last {most} lines or so are kept.",
            mb(bytes)
        );
    }
    format!("About {} MB of memory for each tab once full, at {cols} columns. Wider windows use more.", mb(bytes))
}

impl Render for SettingsForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity();
        let small = |input: &Entity<InputState>| Input::new(input).small();
        let short = |input: &Entity<InputState>| div().w(px(100.)).child(Input::new(input).small());
        let installed = cx.text_system().all_font_names();
        let fonts: Vec<SharedString> =
            FONTS.iter().filter(|f| installed.iter().any(|i| i == *f)).map(|f| (*f).into()).collect();
        let pick = |f: fn(&mut Settings, usize)| {
            let this = this.clone();
            move |i: usize, _: &mut Window, cx: &mut App| {
                this.update(cx, |this, cx| {
                    f(&mut this.settings, i);
                    cx.notify();
                });
            }
        };
        let explain = match self.settings.post_quantum {
            PqMode::Prefer => "Uses post-quantum encryption when the server has it, and normal encryption otherwise.",
            PqMode::Require => "Refuses servers that do not have post-quantum encryption.",
            PqMode::Off => "Never offers it. Only for servers that misbehave.",
        };
        let preview = (self.page == APPEARANCE).then(|| self.font_preview(window, cx)).flatten();
        let memory = self.memory_use(window, cx);
        let rejected = match Shared::settings(cx).rejected_methods.len() {
            0 => "All are allowed.".to_string(),
            1 => "1 is rejected.".into(),
            n => format!("{n} are rejected."),
        };
        let restart = self.settings.drawing != Shared::settings(cx).drawing;
        let form = match self.page {
            LOGIN => {
                let from = this.clone();
                let form = column().child(row(
                    "Default key",
                    choices("default-from", &["None", "Stored key", "Key file"], self.key_from, move |i, _, cx| {
                        from.update(cx, |this, cx| {
                            this.key_from = i;
                            cx.notify();
                        });
                    }),
                ));
                let picked = this.clone();
                let pick = move |id, _: &mut Window, cx: &mut App| {
                    picked.update(cx, |this: &mut Self, cx| {
                        (this.key_from, this.settings.default_stored_key) = (1, Some(id));
                        cx.notify();
                    });
                };
                let form = match self.key_from {
                    0 => form,
                    1 => form.child(row("", stored_row("stored-default", self.settings.default_stored_key.as_ref(), pick, cx))),
                    _ => form.child(row("", key_row("browse-default", &self.key, pick))).child(row(
                        "Key passphrase",
                        self.passphrase.draw("forget-default", |f: &mut Self| &mut f.passphrase, cx),
                    )),
                };
                let master = Shared::get(cx).store.master().map(|m| m.ask_always);
                let button = |id, label| Button::new(id).small().outline().label(label);
                form.child(row(
                    "Master password",
                    line()
                        .child(
                            button("master", if master.is_some() { "Change..." } else { "Set..." })
                                .on_click(|_, window, cx| super::master::edit(window, cx)),
                        )
                        .when(master.is_some(), |line| {
                            line.child(
                                button("no-master", "Remove...").on_click(|_, window, cx| super::master::remove(window, cx)),
                            )
                        }),
                ))
                .children(master.map(|always| {
                    row("Ask for it", choices("ask-master", &super::master::ASK, usize::from(!always), |i, window, cx| {
                        super::master::ask_always(i == 0, window, cx);
                    }))
                }))
            }
            SERVERS => column()
                .child(row(
                    "Reopen tabs",
                    choices("restore", &["Off", "On"], self.settings.restore_tabs as usize, pick(|s, i| s.restore_tabs = i == 1)),
                ))
                .child(row(
                    "New servers",
                    line().child(Button::new("defaults").small().outline().label("Choose defaults...").on_click(
                        |_, window, cx| super::server::edit_defaults(window, cx),
                    )),
                ))
                .child(row(
                    "putty-nd",
                    line().child(Button::new("import").small().outline().label("Import servers...").on_click(
                        |_, window, cx| {
                            window.close_dialog(cx);
                            window.defer(cx, super::import::open);
                        },
                    )),
                )),
            CONNECTION => column()
                .child(row(
                    "Post-quantum",
                    choices(
                        "pq",
                        &["Prefer", "Require", "Off"],
                        self.settings.post_quantum as usize,
                        pick(|s, i| s.post_quantum = [PqMode::Prefer, PqMode::Require, PqMode::Off][i]),
                    ),
                ))
                .child(row("", hint(explain, cx)))
                .child(row(
                    "Methods",
                    line()
                        .child(Button::new("methods").small().outline().label("Choose encryption methods...").on_click(
                            |_, window, cx| super::methods::open(window, cx),
                        ))
                        .child(hint(rejected, cx)),
                ))
                .child(row(
                    "Keepalive",
                    line().child(short(&self.keepalive)).child(div().text_sm().child("seconds, 0 for off")),
                ))
                .child(row(
                    "Lost connection",
                    choices(
                        "reconnect",
                        &["Stay closed", "Reconnect"],
                        self.settings.reconnect as usize,
                        pick(|s, i| s.reconnect = i == 1),
                    ),
                ))
                .child(row(
                    "Nagle's algorithm",
                    choices("nagle", &["Off", "On"], self.settings.nagle as usize, pick(|s, i| s.nagle = i == 1)),
                )),
            APPEARANCE => column()
                .child(ThemeEditor::choice(&self.themes, cx))
                .child(row("Font", {
                    let (target, names) = (self.font.clone(), fonts.clone());
                    line()
                        .child(div().flex_1().child(small(&self.font)))
                        .child(dropdown("fonts", "Choose", fonts, move |i, window, cx| {
                            target.update(cx, |input, cx| input.set_value(names[i].clone(), window, cx));
                        }))
                        .child(div().text_sm().child("Size"))
                        .child(div().w(px(70.)).child(small(&self.font_size)))
                }))
                .children(preview.map(|p| row("Preview", p)))
                .children(ThemeEditor::details(&self.themes, cx))
                .child(row(
                    "Scrollback",
                    line().child(short(&self.scrollback)).child(div().text_sm().child("lines, for new tabs")),
                ))
                .children(memory.map(|text| row("", hint(text, cx)))),
            FILES => column().child(row("Editor", {
                let target = self.editor.clone();
                line().child(div().flex_1().child(small(&self.editor))).child(
                    Button::new("browse-editor").small().outline().label("Browse...").on_click(move |_, window, cx| {
                        let target = target.clone();
                        super::pick_file(window, cx, move |path, window, cx| {
                            target.update(cx, |input, cx| input.set_value(path.display().to_string(), window, cx));
                        });
                    }),
                )
            }))
            .child(row("Speed limit", {
                const SPEEDS: [(&str, &str); 6] =
                    [("No limit", ""), ("500 KB/s", "500"), ("1 MB/s", "1024"), ("2 MB/s", "2048"), ("5 MB/s", "5120"), ("10 MB/s", "10240")];
                let target = self.speed.clone();
                line().child(div().w(px(150.)).child(small(&self.speed))).child(div().text_sm().child("KB per second")).child(
                    dropdown("speed", "Choose", SPEEDS.map(|s| s.0.into()).into(), move |i, window, cx| {
                        target.update(cx, |input, cx| input.set_value(SPEEDS[i].1, window, cx));
                    }),
                )
            }))
            .child(row(
                "Copy at once",
                line().child(short(&self.at_once)).child(div().text_sm().child("files of a folder. More is faster for many small ones")),
            )),
            HOTKEYS => self.render_hotkeys(cx),
            _ => column()
                .child(row(
                    "Draw with",
                    choices(
                        "drawing",
                        &["Automatic", "CPU"],
                        self.settings.drawing as usize,
                        pick(|s, i| s.drawing = [Drawing::Automatic, Drawing::Cpu][i]),
                    ),
                ))
                .when(restart, |form| form.child(row("", hint(format!("This applies after you restart {APP_NAME}."), cx))))
                .child(self.limit_row("screen", "Highest rate", &self.screen, "Match screen", &["240", "144", "120", "60", "30"]))
                .child(self.limit_row("background", "In background", &self.background, "No extra limit", &["60", "30", "10", "5", "1"]))
                .child(self.limit_row("battery", "On battery", &self.battery, "No extra limit", &["120", "60", "30"])),
        };
        let save = Button::new("save").primary().label("Save").on_click(
            cx.listener(|this, _, window, cx| this.save(window, cx)),
        );
        let footer = column()
            .children(self.error.clone().map(|e| problem(e, cx)))
            .child(
                buttons()
                    .child(cancel())
                    .child(save),
            );
        super::pages(&PAGES, self.page, form, footer, window, move |i, _, cx| {
            this.update(cx, |this, cx| {
                (this.page, this.catching) = (i, None);
                cx.notify();
            });
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_is_described() {
        assert!(memory_text(120, 10_000).starts_with("About 12 MB"), "{}", memory_text(120, 10_000));
        assert!(memory_text(300, 1_000_000).contains("the most a tab may use"));
        assert!(memory_text(120, 0).starts_with("About 1 MB"));
    }

    #[test]
    fn numbers() {
        assert_eq!(limit("", "x"), Ok(None));
        assert_eq!(limit("60", "x"), Ok(Some(60)));
        assert!(limit("0", "x").is_err() && limit("fast", "x").is_err());
        assert!(number("NaN", "x", 5., 72.).is_err());
        assert_eq!(number("11.5", "x", 5., 72.), Ok(11.5));
    }
}

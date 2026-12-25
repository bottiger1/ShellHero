//! Settings for the whole app.

use gpui_kit::{
    App, Context, Entity, Render, SharedString, Window,
    component::{
        Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputState},
    },
    div, prelude::*, px,
};
use sshtabs_core::store::{Drawing, PqMode, Settings};

use super::{
    SecretField, buttons, cancel, choices, column, dropdown, heading, hint, line, problem, row,
    server::{key_file, key_row}, text, value,
};
use crate::shared::Shared;

/// Fonts whose letters all have the same width, of those installed.
const FONTS: [&str; 16] = [
    "Consolas", "Cascadia Mono", "Cascadia Code", "Courier New", "DejaVu Sans Mono", "Fira Code", "Fira Mono",
    "Hack", "IBM Plex Mono", "Inconsolata", "Iosevka", "JetBrains Mono", "Lucida Console", "Roboto Mono",
    "Source Code Pro", "Ubuntu Mono",
];

struct SettingsForm {
    settings: Settings,
    key: Entity<InputState>,
    passphrase: SecretField,
    font: Entity<InputState>,
    font_size: Entity<InputState>,
    scrollback: Entity<InputState>,
    keepalive: Entity<InputState>,
    screen: Entity<InputState>,
    background: Entity<InputState>,
    battery: Entity<InputState>,
    error: Option<String>,
}

pub fn open(window: &mut Window, cx: &mut App) {
    let s = Shared::settings(cx).clone();
    let limit = |v: Option<u32>| v.map(|v| v.to_string()).unwrap_or_default();
    let key = s.default_key.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
    let form = SettingsForm {
        key: text(&key, "None", window, cx),
        passphrase: SecretField::new(s.default_key_passphrase.clone(), window, cx),
        font: text(&s.font, "Consolas", window, cx),
        font_size: text(&s.font_size.to_string(), "11", window, cx),
        scrollback: text(&s.scrollback.to_string(), "10000", window, cx),
        keepalive: text(&s.keepalive_seconds.to_string(), "30", window, cx),
        screen: text(&limit(s.frame_limits.screen), "Match screen", window, cx),
        background: text(&limit(s.frame_limits.background), "No extra limit", window, cx),
        battery: text(&limit(s.frame_limits.battery), "No extra limit", window, cx),
        settings: s,
        error: None,
    };
    let form = cx.new(|_| form);
    super::show("Settings", 620., form, SettingsForm::save, window, cx);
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

impl SettingsForm {
    fn read(&self, cx: &App) -> Result<Settings, String> {
        let mut s = self.settings.clone();
        let key = value(&self.key, cx);
        s.default_key = if key.is_empty() { None } else { Some(key_file(&key)?) };
        s.default_key_passphrase = self.passphrase.read(cx)?;
        let font = value(&self.font, cx);
        s.font = if font.is_empty() { Settings::default().font } else { font };
        s.font_size = number(&value(&self.font_size, cx), "The font size", 5., 72.)?;
        s.scrollback = number(&value(&self.scrollback, cx), "The scrollback", 0, 1_000_000)?;
        s.keepalive_seconds = number(&value(&self.keepalive, cx), "The keepalive", 0, 3600)?;
        s.frame_limits.screen = limit(&value(&self.screen, cx), "The frame limit")?;
        s.frame_limits.background = limit(&value(&self.background, cx), "The background limit")?;
        s.frame_limits.battery = limit(&value(&self.battery, cx), "The battery limit")?;
        Ok(s)
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let result = self.read(cx).and_then(|new| {
            Shared::change(cx, |store| {
                // The colours are changed in their own window, which may have been used meanwhile.
                let theme = store.settings.theme.clone();
                store.settings = Settings { theme, ..new };
            })
        });
        match result {
            Ok(()) => window.close_dialog(cx),
            Err(e) => self.error = Some(e),
        }
        cx.notify();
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
        let restart = self.settings.drawing != Shared::settings(cx).drawing;
        let form = column()
            .pr_2()
            .child(heading("Login"))
            .child(row("Default key", key_row("browse-default", &self.key)))
            .child(row(
                "Key passphrase",
                self.passphrase.draw("forget-default", |f: &mut Self| &mut f.passphrase, cx),
            ))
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
                "Keepalive",
                line().child(short(&self.keepalive)).child(div().text_sm().child("seconds, 0 for off")),
            ))
            .child(heading("Terminal"))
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
            .child(row(
                "Scrollback",
                line().child(short(&self.scrollback)).child(div().text_sm().child("lines, for new tabs")),
            ))
            .child(row(
                "Colours",
                line().child(Button::new("colours").small().outline().label("Choose colours...").on_click(
                    |_, window, cx| super::themes::open(window, cx),
                )),
            ))
            .child(heading("Drawing"))
            .child(row(
                "Draw with",
                choices(
                    "drawing",
                    &["Automatic", "CPU"],
                    self.settings.drawing as usize,
                    pick(|s, i| s.drawing = [Drawing::Automatic, Drawing::Cpu][i]),
                ),
            ))
            .when(restart, |form| form.child(row("", hint("This applies after you restart SshTabs.", cx))))
            .child(self.limit_row("screen", "Highest rate", &self.screen, "Match screen", &["240", "144", "120", "60", "30"]))
            .child(self.limit_row("background", "In background", &self.background, "No extra limit", &["60", "30", "10", "5", "1"]))
            .child(self.limit_row("battery", "On battery", &self.battery, "No extra limit", &["120", "60", "30"]))
            .child(heading("Import"))
            .child(row(
                "putty-nd",
                line().child(Button::new("import").small().outline().label("Import servers...").on_click(
                    |_, window, cx| {
                        window.close_dialog(cx);
                        window.defer(cx, super::import::open);
                    },
                )),
            ))
            ;
        let save = Button::new("save").primary().label("Save").on_click(
            cx.listener(|this, _, window, cx| this.save(window, cx)),
        );
        let footer = column()
            .children(self.error.clone().map(|e| problem(e, cx)))
            .child(buttons().child(cancel()).child(save));
        super::sheet(form, footer, window)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        assert_eq!(limit("", "x"), Ok(None));
        assert_eq!(limit("60", "x"), Ok(Some(60)));
        assert!(limit("0", "x").is_err() && limit("fast", "x").is_err());
        assert!(number("NaN", "x", 5., 72.).is_err());
        assert_eq!(number("11.5", "x", 5., 72.), Ok(11.5));
    }
}

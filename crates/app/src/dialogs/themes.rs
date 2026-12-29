//! Choosing, copying and changing colours.

use gpui_kit::{
    App, Context, Div, Entity, Hsla, Rgba, Subscription, Window,
    component::{
        Sizable as _,
        button::Button,
        checkbox::Checkbox,
        color_picker::{ColorPicker, ColorPickerState},
        input::{Input, InputEvent, InputState},
    },
    div, prelude::*,
};
use shellhero_core::{store::{Store, Theme, built_in}, term::Rgb};

use super::{dropdown, hint, line, row, text, value};
use crate::{shared::Shared, terminal_view::hsla};

const NAMES: [&str; 20] = [
    "Text", "Background", "Cursor", "Selection", "Black", "Red", "Green", "Yellow", "Blue", "Magenta", "Cyan",
    "White", "Bright black", "Bright red", "Bright green", "Bright yellow", "Bright blue", "Bright magenta",
    "Bright cyan", "Bright white",
];

fn color(theme: &mut Theme, i: usize) -> &mut Rgb {
    match i {
        0 => &mut theme.foreground,
        1 => &mut theme.background,
        2 => &mut theme.cursor,
        3 => &mut theme.selection,
        _ => &mut theme.colors[i - 4],
    }
}

fn rgb(color: Hsla) -> Rgb {
    let c = Rgba::from(color);
    let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    Rgb(byte(c.r), byte(c.g), byte(c.b))
}

/// The theme part of the settings. Nothing is saved until the settings are.
pub struct ThemeEditor {
    themes: Vec<Theme>,
    /// The first ones came with the app and cannot be changed.
    built_in: usize,
    at: usize,
    /// The user's own when this was opened, to tell which are new.
    before: Vec<String>,
    name: Entity<InputState>,
    pickers: Vec<Entity<ColorPickerState>>,
    changes: Vec<Subscription>,
    _renames: Subscription,
}

impl ThemeEditor {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let store = &Shared::get(cx).store;
        let (themes, now) = (store.themes(), store.theme().name);
        let before = store.custom_themes.iter().map(|t| t.name.clone()).collect();
        let name = text("", "Name", window, cx);
        let renames = cx.subscribe(&name, |this, input, e: &InputEvent, cx| {
            if let InputEvent::Change = e {
                let name = value(&input, cx);
                if let Some(theme) = this.own() {
                    theme.name = name;
                    cx.notify();
                }
            }
        });
        let at = themes.iter().position(|t| t.name == now).unwrap_or(0);
        let mut this = Self {
            themes,
            built_in: built_in().len(),
            at,
            before,
            name,
            pickers: Vec::new(),
            changes: Vec::new(),
            _renames: renames,
        };
        this.select(at, window, cx);
        this
    }

    pub fn theme(&self) -> &Theme {
        &self.themes[self.at]
    }

    /// The chosen theme, if it may be changed.
    fn own(&mut self) -> Option<&mut Theme> {
        if self.at < self.built_in { None } else { self.themes.get_mut(self.at) }
    }

    fn select(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.at = at;
        self.pickers.clear();
        self.changes.clear();
        if let Some(mut theme) = self.own().cloned() {
            self.name.update(cx, |i, cx| i.set_value(theme.name.clone(), window, cx));
            for i in 0..NAMES.len() {
                let value = hsla(*color(&mut theme, i));
                let picker = cx.new(|cx| ColorPickerState::new(window, cx).default_value(value));
                self.changes.push(cx.observe(&picker, move |this, picker, cx| {
                    if let Some(new) = picker.read(cx).displayed_color()
                        && let Some(theme) = this.own()
                    {
                        *color(theme, i) = rgb(new);
                        cx.notify();
                    }
                }));
                self.pickers.push(picker);
            }
        }
        cx.notify();
    }

    fn duplicate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = free_name(&self.theme().name, &self.themes);
        self.themes.push(Theme { name, ..self.theme().clone() });
        self.select(self.themes.len() - 1, window, cx);
    }

    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.own().is_some() {
            self.themes.remove(self.at);
            self.select(0, window, cx);
        }
    }

    pub fn check(&self) -> Result<(), String> {
        for (i, t) in self.themes.iter().enumerate() {
            if t.name.is_empty() {
                return Err("Type a name for the theme.".into());
            }
            if self.themes[..i].iter().any(|o| o.name == t.name) {
                return Err(format!("Two themes are called {}.", t.name));
            }
        }
        Ok(())
    }

    pub fn edits(&self) -> ThemeEdits {
        ThemeEdits {
            own: self.themes[self.built_in..].to_vec(),
            before: self.before.clone(),
            chosen: self.theme().name.clone(),
        }
    }

    pub fn choice(this: &Entity<Self>, cx: &App) -> Div {
        let editor = this.read(cx);
        let names = editor.themes.iter().map(|t| t.name.clone().into()).collect();
        let (pick, copy, delete) = (this.clone(), this.clone(), this.clone());
        row(
            "Theme",
            line()
                .child(dropdown("theme", editor.theme().name.clone(), names, move |i, window, cx| {
                    pick.update(cx, |this, cx| this.select(i, window, cx));
                }))
                .child(Button::new("duplicate").small().outline().label("Duplicate").on_click(move |_, window, cx| {
                    copy.update(cx, |this, cx| this.duplicate(window, cx));
                }))
                .when(editor.at >= editor.built_in, |line| {
                    line.child(Button::new("delete").small().outline().label("Delete").on_click(move |_, window, cx| {
                        delete.update(cx, |this, cx| this.delete(window, cx));
                    }))
                }),
        )
    }

    /// What can be changed about the chosen theme. Nothing for one that came with the app.
    pub fn details(this: &Entity<Self>, cx: &App) -> Vec<Div> {
        let editor = this.read(cx);
        if editor.at < editor.built_in {
            return vec![row("", hint("Duplicate a theme to change its colours.", cx))];
        }
        let bold = this.clone();
        let pickers = editor.pickers.iter().zip(NAMES).map(|(p, name)| {
            line().gap_2().text_sm().child(ColorPicker::new(p).small()).child(name)
        });
        vec![
            row("Theme name", Input::new(&editor.name).small()),
            row("Colours", div().grid().grid_cols(3).gap_2().children(pickers)),
            row(
                "",
                Checkbox::new("bold")
                    .label("Show bold text in a bright colour")
                    .checked(editor.theme().bold_is_bright)
                    .on_click(move |on: &bool, _, cx| {
                        let on = *on;
                        bold.update(cx, |this, cx| {
                            if let Some(theme) = this.own() {
                                theme.bold_is_bright = on;
                                cx.notify();
                            }
                        });
                    }),
            ),
        ]
    }
}

/// What to save.
pub struct ThemeEdits {
    own: Vec<Theme>,
    before: Vec<String>,
    chosen: String,
}

impl ThemeEdits {
    pub fn save(mut self, store: &mut Store) {
        // An import may have added some meanwhile.
        store.custom_themes.retain(|t| !self.before.contains(&t.name) && self.own.iter().all(|o| o.name != t.name));
        self.own.append(&mut store.custom_themes);
        store.custom_themes = self.own;
        store.settings.theme = self.chosen;
    }
}

fn free_name(base: &str, themes: &[Theme]) -> String {
    (1..)
        .map(|n| if n == 1 { format!("{base} copy") } else { format!("{base} copy {n}") })
        .find(|n| themes.iter().all(|t| t.name != *n))
        .expect("there is always a free number")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saving_keeps_themes_added_meanwhile() {
        let named = |name: &str| Theme { name: name.into(), ..built_in()[0].clone() };
        let dir = std::env::temp_dir().join("shellhero-no-such-folder");
        let mut store = Store::open(&dir).unwrap();
        store.custom_themes = ["Deleted", "Old name", "Imported"].map(named).into();
        let before = vec!["Deleted".into(), "Old name".into()];
        ThemeEdits { own: vec![named("New name")], before, chosen: "New name".into() }.save(&mut store);
        let names: Vec<_> = store.custom_themes.iter().map(|t| t.name.as_str()).collect();
        assert_eq!((names, store.theme().name.as_str()), (vec!["New name", "Imported"], "New name"));
    }

    #[test]
    fn copies_get_a_free_name() {
        let named = |name: &str| Theme { name: name.into(), ..built_in()[0].clone() };
        let mut themes = vec![named("A")];
        assert_eq!(free_name("A", &themes), "A copy");
        themes.push(named("A copy"));
        assert_eq!(free_name("A", &themes), "A copy 2");
    }
}

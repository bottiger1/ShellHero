//! Choosing, copying and changing colours.

use gpui_kit::{
    App, Context, Entity, Hsla, Render, Rgba, Subscription, Window,
    component::{
        Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        color_picker::{ColorPicker, ColorPickerState},
        input::{Input, InputState},
    },
    div, prelude::*,
};
use sshtabs_core::{store::{Theme, built_in}, term::Rgb};

use super::{buttons, cancel, column, dropdown, hint, line, problem, row, text, value};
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

struct ThemesForm {
    /// The name before editing. `None` while looking at a built-in theme.
    editing: Option<String>,
    theme: Theme,
    name: Entity<InputState>,
    pickers: Vec<Entity<ColorPickerState>>,
    changes: Vec<Subscription>,
    error: Option<String>,
}

pub fn open(window: &mut Window, cx: &mut App) {
    let theme = Shared::get(cx).store.theme_for(&Default::default());
    let form = cx.new(|cx| {
        let mut form = ThemesForm {
            editing: None,
            name: text("", "Name", window, cx),
            theme: theme.clone(),
            pickers: Vec::new(),
            changes: Vec::new(),
            error: None,
        };
        form.load(theme, window, cx);
        form
    });
    super::show("Colours", 640., form, |_, _, _| {}, window, cx);
}

impl ThemesForm {
    fn load(&mut self, theme: Theme, window: &mut Window, cx: &mut Context<Self>) {
        let custom = Shared::get(cx).store.custom_themes.iter().any(|t| t.name == theme.name);
        self.editing = custom.then(|| theme.name.clone());
        self.name.update(cx, |i, cx| i.set_value(theme.name.clone(), window, cx));
        self.theme = theme;
        self.error = None;
        self.pickers.clear();
        self.changes.clear();
        if custom {
            for i in 0..NAMES.len() {
                let value = hsla(*color(&mut self.theme, i));
                let picker = cx.new(|cx| ColorPickerState::new(window, cx).default_value(value));
                self.changes.push(cx.observe(&picker, move |this, picker, cx| {
                    if let Some(new) = picker.read(cx).displayed_color() {
                        *color(&mut this.theme, i) = rgb(new);
                        cx.notify();
                    }
                }));
                self.pickers.push(picker);
            }
        }
        cx.notify();
    }

    fn duplicate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let names: Vec<_> = Shared::get(cx).store.themes().into_iter().map(|t| t.name).collect();
        let base = &self.theme.name;
        let name = (1..)
            .map(|n| if n == 1 { format!("{base} copy") } else { format!("{base} copy {n}") })
            .find(|n| !names.contains(n))
            .expect("there is always a free number");
        let theme = Theme { name, ..self.theme.clone() };
        let copy = theme.clone();
        match Shared::change(cx, |store| store.custom_themes.push(copy)) {
            Ok(()) => self.load(theme, window, cx),
            Err(e) => self.error = Some(e),
        }
        cx.notify();
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(old) = self.editing.clone() else { return };
        let name = value(&self.name, cx);
        let taken = Shared::get(cx).store.themes().iter().any(|t| t.name == name && t.name != old);
        if name.is_empty() || taken {
            self.error = Some(if taken { "Another theme has this name." } else { "Type a name." }.into());
            return cx.notify();
        }
        self.theme.name = name.clone();
        let theme = self.theme.clone();
        let result = Shared::change(cx, |store| {
            if let Some(t) = store.custom_themes.iter_mut().find(|t| t.name == old) {
                *t = theme;
            }
            // Whatever used the old name keeps this theme.
            if store.settings.theme == old {
                store.settings.theme = name.clone();
            }
            for s in store.servers.iter_mut().chain(&mut store.settings.server_defaults) {
                if s.theme.as_ref() == Some(&old) {
                    s.theme = Some(name.clone());
                }
            }
        });
        match result {
            Ok(()) => window.close_dialog(cx),
            Err(e) => {
                self.error = Some(e);
                cx.notify();
            }
        }
    }

    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self.editing.clone() else { return };
        let this = cx.entity();
        super::confirm(
            format!("Delete {name}?"),
            "Servers that use it go back to the default colours.",
            "Delete",
            window,
            cx,
            move |window, cx| {
                let result = Shared::change(cx, |store| {
                    store.custom_themes.retain(|t| t.name != name);
                    if store.settings.theme == name {
                        store.settings.theme = sshtabs_core::store::DEFAULT_THEME.into();
                    }
                    for s in store.servers.iter_mut().chain(&mut store.settings.server_defaults) {
                        s.theme.take_if(|t| *t == name);
                    }
                });
                this.update(cx, |this, cx| {
                    this.load(built_in()[0].clone(), window, cx);
                    this.error = result.err();
                });
            },
        );
    }

    fn preview(&self) -> impl IntoElement + use<> {
        let t = &self.theme;
        let on = |i: usize, text: &'static str| div().text_color(hsla(t.colors[i])).child(text);
        let line = || div().flex().gap_2();
        let bold = |i: usize, text: &'static str| {
            on(if t.bold_is_bright { i + 8 } else { i }, text).font_weight(gpui_kit::FontWeight::BOLD)
        };
        let swatches = |from: usize| {
            div().flex().children((from..from + 8).map(|i| div().w_8().h_4().bg(hsla(t.colors[i]))))
        };
        div()
            .p_3()
            .rounded_md()
            .font_family("Consolas")
            .text_sm()
            .bg(hsla(t.background))
            .text_color(hsla(t.foreground))
            .child(line().child(on(2, "me@web-1")).child(on(4, "~/site")).child("$ ls --color"))
            .child(
                line()
                    .child(bold(4, "images"))
                    .child(bold(2, "deploy.sh"))
                    .child(on(6, "current"))
                    .child(on(1, "backup.tar"))
                    .child(on(3, "notes"))
                    .child(on(5, "photo.png")),
            )
            .child(
                line()
                    .child(div().bg(hsla(t.selection)).child("selected text"))
                    .child(div().bg(hsla(t.cursor)).w_2().h_5()),
            )
            .child(swatches(0))
            .child(swatches(8))
    }
}

impl Render for ThemesForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity();
        let store = &Shared::get(cx).store;
        let themes = store.themes();
        let names = themes.iter().map(|t| t.name.clone().into()).collect();
        let shown = self.editing.clone().unwrap_or_else(|| self.theme.name.clone());
        let is_default = store.settings.theme == shown;
        let mut form = column()
            .pr_2()
            .child(
                line()
                    .child(dropdown("pick-theme", shown.clone(), names, move |i, window, cx| {
                        let theme = themes[i].clone();
                        this.update(cx, |this, cx| this.load(theme, window, cx));
                    }))
                    .child(Button::new("duplicate").small().outline().label("Duplicate").on_click(
                        cx.listener(|this, _, window, cx| this.duplicate(window, cx)),
                    ))
                    .when(self.editing.is_some(), |line| {
                        line.child(Button::new("delete").small().outline().label("Delete...").on_click(
                            cx.listener(|this, _, window, cx| this.delete(window, cx)),
                        ))
                    })
                    .child(div().flex_1())
                    .child(if is_default {
                        hint("This is the default", cx).into_any_element()
                    } else {
                        Button::new("default")
                            .small()
                            .outline()
                            .label("Make default")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let name = shown.clone();
                                this.error = Shared::change(cx, |store| store.settings.theme = name).err();
                                cx.notify();
                            }))
                            .into_any_element()
                    }),
            )
            .child(self.preview());
        if self.editing.is_some() {
            form = form
                .child(row("Name", Input::new(&self.name).small()))
                .child(div().grid().grid_cols(4).gap_2().children(self.pickers.iter().zip(NAMES).map(|(p, name)| {
                    line().gap_2().text_sm().child(ColorPicker::new(p).small()).child(name)
                })))
                .child(
                    Checkbox::new("bold")
                        .label("Show bold text in a bright colour")
                        .checked(self.theme.bold_is_bright)
                        .on_click(cx.listener(|this, on: &bool, _, cx| {
                            this.theme.bold_is_bright = *on;
                            cx.notify();
                        })),
                );
        } else {
            form = form.child(hint("Built-in themes cannot be changed. Duplicate one to make your own.", cx));
        }
        let save = Button::new("save").primary().label("Save").on_click(
            cx.listener(|this, _, window, cx| this.save(window, cx)),
        );
        let footer = column()
            .children(self.error.clone().map(|e| problem(e, cx)))
            .when(self.editing.is_some(), |footer| footer.child(buttons().child(cancel()).child(save)));
        super::sheet(form, footer, window)
    }
}

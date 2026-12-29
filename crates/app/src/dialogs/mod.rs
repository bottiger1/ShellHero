//! Windows inside the window, and the pieces they share.

pub mod about;
pub mod bookmarks;
pub mod connection;
pub mod import;
pub mod keys;
pub mod master;
pub mod methods;
pub mod properties;
pub mod server;
pub mod settings;
pub mod themes;

use std::{cell::Cell, path::PathBuf, rc::Rc};

use gpui_kit::{
    AnyElement, App, Context, Div, Entity, Focusable as _, PathPromptOptions, Render, SharedString, Window,
    component::{
        ActiveTheme as _, Selectable as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariant, ButtonVariants as _},
        input::{Input, InputEvent, InputState},
        menu::{DropdownMenu as _, PopupMenuItem},
        scroll::ScrollableElement as _,
    },
    div, prelude::*, px,
};
use shellhero_core::store::Secret;

/// Opens a dialog around a view, which closes itself with `window.close_dialog(cx)`.
/// Enter in one of its fields runs `enter`.
pub fn show<V: Render>(
    title: impl Into<SharedString>,
    width: f32,
    view: Entity<V>,
    enter: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let (title, enter) = (title.into(), Rc::new(enter));
    window.open_dialog(cx, move |dialog, window, _| {
        let (form, enter) = (view.clone(), enter.clone());
        dialog
            .title(title.clone())
            // Without this, Enter closes the dialog and throws the form away.
            .on_ok(move |_, window, cx| {
                form.update(cx, |form, cx| enter(form, window, cx));
                false
            })
            .w(px(width).min(window.viewport_size().width - px(32.)))
            .margin_top(px(40.))
            // A stray click outside must not throw away what was typed.
            .overlay_closable(false)
            .child(view.clone())
    });
}

/// Asks before something that cannot be undone.
pub fn confirm(
    title: impl Into<SharedString>,
    text: impl Into<SharedString>,
    ok: &'static str,
    window: &mut Window,
    cx: &mut App,
    on_ok: impl Fn(&mut Window, &mut App) + 'static,
) {
    let (title, text, on_ok) = (title.into(), text.into(), Rc::new(on_ok));
    window.open_alert_dialog(cx, move |alert, _, _| {
        let on_ok = on_ok.clone();
        alert
            .confirm()
            .title(title.clone())
            .description(text.clone())
            .ok_text(ok)
            .ok_variant(ButtonVariant::Danger)
            .on_ok(move |_, window, cx| {
                on_ok(window, cx);
                true
            })
    });
}

/// Asks for one line of text. `on_ok` returns an error to keep the dialog open.
pub fn ask_text(
    title: impl Into<SharedString>,
    ok: &'static str,
    placeholder: &'static str,
    initial: &str,
    window: &mut Window,
    cx: &mut App,
    on_ok: impl Fn(&str, &mut Window, &mut App) -> Result<(), String> + 'static,
) {
    let input = text(initial, placeholder, window, cx);
    let view = cx.new(|cx| {
        let enter = cx.subscribe_in(&input, window, |this: &mut AskText, _, e: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = e {
                this.submit(window, cx);
            }
        });
        AskText { input: input.clone(), ok, error: None, on_ok: Rc::new(on_ok), _enter: enter }
    });
    let title = title.into();
    let first = Cell::new(true);
    window.open_dialog(cx, move |dialog, window, cx| {
        if first.replace(false) {
            input.focus_handle(cx).focus(window, cx);
        }
        // Enter is handled by the field, which may want to stay open.
        dialog.title(title.clone()).w(px(420.)).on_ok(|_, _, _| false).child(view.clone())
    });
}

type OnText = Rc<dyn Fn(&str, &mut Window, &mut App) -> Result<(), String>>;

struct AskText {
    input: Entity<InputState>,
    ok: &'static str,
    error: Option<String>,
    on_ok: OnText,
    _enter: gpui_kit::Subscription,
}

impl AskText {
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (text, on_ok) = (self.input.read(cx).value().to_string(), self.on_ok.clone());
        if let Err(e) = on_ok(&text, window, cx) {
            self.error = Some(e);
            cx.notify();
        }
    }
}

impl Render for AskText {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        column()
            .child(Input::new(&self.input))
            .children(self.error.clone().map(|e| problem(e, cx)))
            .child(buttons().child(cancel()).child(
                Button::new("ok").primary().label(self.ok).on_click(cx.listener(|this, _, window, cx| {
                    this.submit(window, cx);
                })),
            ))
    }
}

// --- Pieces of forms

/// A form that scrolls when the window is too low for it, above buttons that stay in sight.
pub fn sheet(form: Div, footer: Div, window: &Window) -> Div {
    // The rest is the dialog's title and the space around it.
    let room = window.viewport_size().height - px(150.);
    div()
        .flex()
        .flex_col()
        .max_h(room)
        .child(scrolling(form).flex_1().min_h_0().overflow_y_scrollbar())
        .child(footer.flex_none().pt_4())
}

/// A sheet with several pages, chosen at the left. It stays the same size on every page.
pub fn pages(
    names: &[&'static str],
    page: usize,
    form: Div,
    footer: Div,
    window: &Window,
    pick: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> Div {
    let height = (window.viewport_size().height - px(220.)).clamp(px(120.), px(430.));
    let pick = Rc::new(pick);
    let side = div().w(px(130.)).h_full().flex_none().flex().flex_col().gap_1().children(names.iter().enumerate().map(
        |(i, name)| {
            let pick = pick.clone();
            Button::new(("page", i))
                .ghost()
                .small()
                .w_full()
                .label(*name)
                // Pushes the name to the left. A button centres it otherwise.
                .child(div().flex_1())
                .selected(i == page)
                .on_click(move |_, window, cx| pick(i, window, cx))
        },
    ));
    div()
        .flex()
        .flex_col()
        .child(
            div().flex().gap_4().h(height).child(side).child(
                // The name makes every page scroll by itself.
                div()
                    .id(("page-content", page))
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(scrolling(form).size_full().overflow_y_scrollbar()),
            ),
        )
        .child(footer.flex_none().pt_4())
}

/// Room at the sides: for the focus ring of the fields, and at the right for the scrollbar.
fn scrolling(form: Div) -> Div {
    div().mx(px(-4.)).pl_1().pr(px(20.)).child(form)
}

pub fn column() -> Div {
    div().flex().flex_col().gap_3()
}

pub fn line() -> Div {
    div().flex().items_center().gap_2()
}

pub fn buttons() -> Div {
    line().justify_end().pt_2()
}

pub fn cancel() -> Button {
    Button::new("cancel").label("Cancel").on_click(|_, window, cx| window.close_dialog(cx))
}

pub fn problem(text: impl Into<SharedString>, cx: &App) -> Div {
    div().text_sm().text_color(cx.theme().danger).child(text.into())
}

pub fn hint(text: impl Into<SharedString>, cx: &App) -> Div {
    div().text_sm().text_color(cx.theme().muted_foreground).child(text.into())
}

pub fn heading(text: &'static str) -> Div {
    div().pt_2().font_weight(gpui_kit::FontWeight::SEMIBOLD).child(text)
}

/// A label with its control beside it.
pub fn row(label: impl Into<SharedString>, control: impl IntoElement) -> Div {
    div()
        .flex()
        .items_start()
        .gap_3()
        .child(div().w(px(130.)).flex_none().pt_0p5().text_sm().child(label.into()))
        .child(div().flex_1().min_w_0().child(control))
}

pub fn text(value: &str, placeholder: &'static str, window: &mut Window, cx: &mut App) -> Entity<InputState> {
    let value = value.to_owned();
    cx.new(|cx| InputState::new(window, cx).placeholder(placeholder).default_value(value))
}

pub fn secret(placeholder: &'static str, window: &mut Window, cx: &mut App) -> Entity<InputState> {
    cx.new(|cx| InputState::new(window, cx).placeholder(placeholder).masked(true))
}

pub fn value(input: &Entity<InputState>, cx: &App) -> String {
    input.read(cx).value().trim().to_string()
}

/// A few choices side by side.
pub fn choices(
    id: &'static str,
    options: &[&'static str],
    selected: usize,
    pick: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> Div {
    let pick = Rc::new(pick);
    div().flex().flex_wrap().gap_1().children(options.iter().enumerate().map(|(i, label)| {
        let pick = pick.clone();
        Button::new((id, i))
            .small()
            .outline()
            .label(*label)
            .selected(i == selected)
            .on_click(move |_, window, cx| pick(i, window, cx))
    }))
}

/// A button that shows the current choice and opens a list.
pub fn dropdown(
    id: &'static str,
    current: impl Into<SharedString>,
    options: Vec<SharedString>,
    pick: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let (current, pick) = (current.into(), Rc::new(pick));
    let shown = current.clone();
    Button::new(id)
        .small()
        .outline()
        .label(shown)
        .dropdown_caret(true)
        .dropdown_menu(move |menu, _, _| {
            options.iter().enumerate().fold(menu.max_h(px(320.)).scrollable(true), |menu, (i, option)| {
                let pick = pick.clone();
                menu.item(
                    PopupMenuItem::new(option.clone())
                        .checked(*option == current)
                        .on_click(move |_, window, cx| pick(i, window, cx)),
                )
            })
        })
        .into_any_element()
}

/// Shows whether a password is saved, without showing it. Typing replaces it.
pub struct SecretField {
    pub input: Entity<InputState>,
    pub saved: Option<Secret>,
}

impl SecretField {
    pub fn new(saved: Option<Secret>, window: &mut Window, cx: &mut App) -> Self {
        let hint = if saved.is_some() { "Saved. Type to replace it" } else { "Optional" };
        Self { input: secret(hint, window, cx), saved }
    }

    pub fn read(&self, cx: &App) -> Result<Option<Secret>, String> {
        let typed = self.input.read(cx).value();
        if typed.is_empty() {
            return Ok(self.saved.clone());
        }
        Secret::new(&typed).map(Some).map_err(|e| format!("Windows could not encrypt the password: {e}."))
    }

    pub fn draw<V: Render>(
        &self,
        id: &'static str,
        field: fn(&mut V) -> &mut SecretField,
        cx: &mut Context<V>,
    ) -> Div {
        line().child(div().flex_1().child(Input::new(&self.input).small().mask_toggle())).when(
            self.saved.is_some(),
            |line| {
                line.child(Button::new(id).small().label("Forget").on_click(cx.listener(
                    move |this, _, window, cx| {
                        *field(this) = SecretField::new(None, window, cx);
                        cx.notify();
                    },
                )))
            },
        )
    }
}

/// Lets the user choose a file with Windows' own dialog.
pub fn pick_file(
    window: &mut Window,
    cx: &mut App,
    picked: impl FnOnce(PathBuf, &mut Window, &mut App) + 'static,
) {
    let options = PathPromptOptions { files: true, directories: false, multiple: false, prompt: None };
    pick_paths(options, window, cx, |paths, window, cx| {
        if let Some(path) = paths.into_iter().next() {
            picked(path, window, cx);
        }
    });
}

pub fn pick_paths(
    options: PathPromptOptions,
    window: &mut Window,
    cx: &mut App,
    picked: impl FnOnce(Vec<PathBuf>, &mut Window, &mut App) + 'static,
) {
    let paths = cx.prompt_for_paths(options);
    window
        .spawn(cx, async move |cx| {
            if let Ok(Ok(Some(paths))) = paths.await {
                let _ = cx.update(|window, cx| picked(paths, window, cx));
            }
        })
        .detach();
}

//! The optional master password: asking for it at the start, and setting it.

use std::rc::Rc;

use gpui_kit::{
    App, Context, Entity, Render, Subscription, Window,
    component::{
        ActiveTheme as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputEvent, InputState},
    },
    div, prelude::*, px,
};
use sshtabs_core::store::{MasterError, Store};
use zeroize::Zeroizing;

use super::{buttons, cancel, choices, column, hint, problem, row, secret};
use crate::shared::Shared;

/// Runs something that can fail for two reasons, and saves.
fn change(cx: &mut App, f: impl FnOnce(&mut Store) -> Result<(), MasterError>) -> Result<(), String> {
    let mut done = Ok(());
    let saved = Shared::change(cx, |store| done = f(store));
    done.map_err(|e| e.to_string()).and(saved)
}

fn typed(input: &Entity<InputState>, cx: &App) -> Zeroizing<String> {
    Zeroizing::new(input.read(cx).value().to_string())
}

type Then = Rc<dyn Fn(&mut Window, &mut App)>;

/// Fills the window until the master password is typed.
pub struct Unlock {
    input: Entity<InputState>,
    error: Option<String>,
    then: Then,
    _enter: Subscription,
}

impl Unlock {
    pub fn new(window: &mut Window, cx: &mut Context<Self>, then: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        let input = secret("", window, cx);
        let enter = cx.subscribe_in(&input, window, |this: &mut Self, _, e: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = e {
                this.submit(window, cx);
            }
        });
        let field = input.clone();
        window.defer(cx, move |window, cx| field.update(cx, |input, cx| input.focus(window, cx)));
        Self { input, error: None, then: Rc::new(then), _enter: enter }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let password = typed(&self.input, cx);
        let result = change(cx, |store| store.unlock(&password));
        self.input.update(cx, |input, cx| input.set_value("", window, cx));
        if Shared::get(cx).store.is_locked() {
            self.error = result.err();
        } else {
            let then = self.then.clone();
            window.defer(cx, move |window, cx| then(window, cx));
        }
        cx.notify();
    }

    fn forgotten(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let then = self.then.clone();
        super::confirm(
            "Remove all saved passwords and keys?",
            "They cannot be recovered without the master password. Your servers stay.",
            "Remove",
            window,
            cx,
            move |window, cx| {
                if let Err(e) = Shared::change(cx, Store::give_up_secrets) {
                    crate::alert(&e, cx);
                }
                let then = then.clone();
                window.defer(cx, move |window, cx| then(window, cx));
            },
        );
    }
}

impl Render for Unlock {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div().size_full().flex().items_center().justify_center().child(
            column()
                .w(px(420.))
                .p_5()
                .rounded_lg()
                .border_1()
                .border_color(cx.theme().border)
                .child(div().text_lg().font_weight(gpui_kit::FontWeight::SEMIBOLD).child("Master password"))
                .child(Input::new(&self.input).mask_toggle())
                .children(self.error.clone().map(|e| problem(e, cx)))
                .child(
                    buttons()
                        .child(Button::new("forgotten").ghost().label("Forgot it...").on_click(
                            cx.listener(|this, _, window, cx| this.forgotten(window, cx)),
                        ))
                        .child(div().flex_1())
                        .child(Button::new("unlock").primary().label("Unlock").on_click(
                            cx.listener(|this, _, window, cx| this.submit(window, cx)),
                        )),
                ),
        )
    }
}

struct MasterForm {
    /// Only when there is one already.
    current: Option<Entity<InputState>>,
    new: Entity<InputState>,
    again: Entity<InputState>,
    ask_always: bool,
    error: Option<String>,
}

pub const ASK: [&str; 2] = ["At every start", "Only on another PC"];

/// Sets the master password, or changes it.
pub fn edit(window: &mut Window, cx: &mut App) {
    let set = Shared::get(cx).store.master().is_some();
    let form = MasterForm {
        current: set.then(|| secret("", window, cx)),
        new: secret("", window, cx),
        again: secret("", window, cx),
        ask_always: true,
        error: None,
    };
    let first = form.current.clone().unwrap_or(form.new.clone());
    let form = cx.new(|_| form);
    super::show(if set { "Change master password" } else { "Set master password" }, 560., form, MasterForm::save, window, cx);
    window.defer(cx, move |window, cx| first.update(cx, |input, cx| input.focus(window, cx)));
}

pub fn remove(window: &mut Window, cx: &mut App) {
    super::confirm(
        "Remove the master password?",
        "Saved passwords and keys will only open with your Windows account on this PC.",
        "Remove",
        window,
        cx,
        |_, cx| {
            if let Err(e) = change(cx, Store::remove_master) {
                crate::alert(&e, cx);
            }
        },
    );
}

/// Chooses between always asking and only on another PC.
pub fn ask_always(on: bool, cx: &mut App) {
    if let Err(e) = change(cx, |store| store.set_ask_always(on)) {
        crate::alert(&e, cx);
    }
}

impl MasterForm {
    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let new = typed(&self.new, cx);
        let current = self.current.as_ref().map(|input| typed(input, cx));
        let always = self.ask_always;
        let result = if new != typed(&self.again, cx) {
            Err("The two passwords are not the same.".into())
        } else {
            change(cx, |store| match (&current, store.master()) {
                (Some(current), Some(master)) => {
                    master.check(current)?;
                    store.change_master(&new)
                }
                _ => store.set_master(&new, always),
            })
        };
        match result {
            Ok(()) => window.close_dialog(cx),
            Err(e) => self.error = Some(e),
        }
        cx.notify();
    }
}

impl Render for MasterForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let field = |input: &Entity<InputState>| Input::new(input).mask_toggle();
        let this = cx.entity();
        column()
            .children(self.current.as_ref().map(|input| row("Current one", field(input))))
            .child(row("New password", field(&self.new)))
            .child(row("Repeat it", field(&self.again)))
            .when(self.current.is_none(), |form| {
                form.child(row(
                    "Ask for it",
                    choices("ask-master", &ASK, usize::from(!self.ask_always), move |i, _, cx| {
                        this.update(cx, |this, cx| {
                            this.ask_always = i == 0;
                            cx.notify();
                        });
                    }),
                ))
            })
            .child(hint("If you forget it, saved passwords and keys cannot be recovered.", cx))
            .children(self.error.clone().map(|e| problem(e, cx)))
            .child(buttons().child(cancel()).child(
                Button::new("ok").primary().label("Save").on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
            ))
    }
}

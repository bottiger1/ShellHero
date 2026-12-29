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
use shellhero_core::store::{MasterError, Store};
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

type Step = fn(&mut Store, &str) -> Result<(), MasterError>;

/// Asks for the current master password before doing something that needs it.
struct Confirm {
    input: Entity<InputState>,
    ok: &'static str,
    step: Step,
    error: Option<String>,
}

fn with_password(title: &'static str, ok: &'static str, step: Step, window: &mut Window, cx: &mut App) {
    let input = secret("", window, cx);
    let form = cx.new(|_| Confirm { input: input.clone(), ok, step, error: None });
    super::show(title, 480., form, Confirm::run, window, cx);
    window.defer(cx, move |window, cx| input.update(cx, |input, cx| input.focus(window, cx)));
}

pub fn remove(window: &mut Window, cx: &mut App) {
    with_password("Remove the master password", "Remove", |store, password| store.remove_master(password), window, cx);
}

/// Chooses between always asking and only on another PC.
pub fn ask_always(on: bool, window: &mut Window, cx: &mut App) {
    if Shared::get(cx).store.master().is_some_and(|m| m.ask_always == on) {
        return;
    }
    if on {
        with_password("Ask at every start", "Save", |store, password| store.set_ask_always(password, true), window, cx);
    } else {
        with_password("Ask only on another PC", "Save", |store, password| store.set_ask_always(password, false), window, cx);
    }
}

impl Confirm {
    fn run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let password = typed(&self.input, cx);
        let step = self.step;
        match change(cx, |store| step(store, &password)) {
            Ok(()) => {
                window.close_dialog(cx);
                if Shared::get(cx).store.master().is_some_and(|m| m.ask_always) {
                    window.defer(cx, offer_cleanup);
                }
            }
            Err(e) => self.error = Some(e),
        }
        cx.notify();
    }
}

impl Render for Confirm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        column()
            .child(row("Master password", Input::new(&self.input).mask_toggle()))
            .children(self.error.clone().map(|e| problem(e, cx)))
            .child(buttons().child(cancel()).child(
                Button::new("ok").primary().label(self.ok).on_click(cx.listener(|this, _, window, cx| this.run(window, cx))),
            ))
    }
}

/// Offers to delete older files, which can be read without the current master password.
fn offer_cleanup(window: &mut Window, cx: &mut App) {
    let files = Shared::get(cx).store.older_copies(Store::old_dir().as_deref());
    if files.is_empty() {
        return;
    }
    let names: Vec<_> = files.iter().map(|f| f.display().to_string()).collect();
    super::confirm(
        "Delete older copies?",
        format!("They may open without the current master password. This cannot be undone.\n{}", names.join("\n")),
        "Delete",
        window,
        cx,
        move |_, cx| {
            let failed: Vec<_> = files.iter().filter_map(|f| Some(format!("{}: {}", f.display(), std::fs::remove_file(f).err()?))).collect();
            if !failed.is_empty() {
                crate::alert(&failed.join("\n"), cx);
            }
        },
    );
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
                (Some(current), Some(_)) => store.change_master(current, &new),
                _ => store.set_master(&new, always),
            })
        };
        match result {
            Ok(()) => {
                window.close_dialog(cx);
                window.defer(cx, offer_cleanup);
            }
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

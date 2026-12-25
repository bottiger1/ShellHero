//! Choosing which encryption methods may be used, by name.

use std::collections::HashSet;

use gpui_kit::{
    App, Context, Render, Window,
    component::{
        Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
    },
    div, prelude::*,
};
use sshtabs_core::ssh::{is_post_quantum, methods};

use super::{buttons, cancel, column, heading, hint, problem};
use crate::shared::Shared;

struct MethodsForm {
    rejected: HashSet<String>,
    error: Option<String>,
}

pub fn open(window: &mut Window, cx: &mut App) {
    let rejected = Shared::settings(cx).rejected_methods.iter().cloned().collect();
    let form = cx.new(|_| MethodsForm { rejected, error: None });
    super::show("Encryption methods", 820., form, MethodsForm::save, window, cx);
}

/// The first kind that would have nothing left.
fn emptied(rejected: &HashSet<String>) -> Option<&'static str> {
    methods().into_iter().find(|(_, names)| names.iter().all(|n| rejected.contains(n))).map(|(what, _)| what)
}

impl MethodsForm {
    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut names: Vec<_> = self.rejected.iter().cloned().collect();
        names.sort();
        let result = match emptied(&self.rejected) {
            Some(what) => Err(format!("Keep at least one {what} method, or nothing can connect.")),
            None => Shared::change(cx, |store| store.settings.rejected_methods = names),
        };
        match result {
            Ok(()) => window.close_dialog(cx),
            Err(e) => self.error = Some(e),
        }
        cx.notify();
    }
}

impl Render for MethodsForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut form = column().pr_2().child(hint(
            "Untick a method to reject it. It is then never used, for any server. New connections follow this.",
            cx,
        ));
        for (what, names) in methods() {
            let title = match what {
                "key exchange" => "Key exchange",
                "encryption" => "Encryption",
                "integrity check" => "Integrity check",
                _ => "Server key",
            };
            form = form.child(heading(title)).child(div().grid().grid_cols(2).gap_2().children(
                names.into_iter().map(|name| {
                    let label =
                        if is_post_quantum(&name) { format!("{name} (post-quantum)") } else { name.clone() };
                    Checkbox::new(gpui_kit::SharedString::from(name.clone()))
                        .label(label)
                        .checked(!self.rejected.contains(&name))
                        .on_click(cx.listener(move |this, allowed: &bool, _, cx| {
                            if *allowed {
                                this.rejected.remove(&name);
                            } else {
                                this.rejected.insert(name.clone());
                            }
                            this.error = None;
                            cx.notify();
                        }))
                }),
            ));
        }
        let footer = column().children(self.error.clone().map(|e| problem(e, cx))).child(
            buttons()
                .child(Button::new("all").small().label("Allow all").on_click(cx.listener(|this, _, _, cx| {
                    this.rejected.clear();
                    this.error = None;
                    cx.notify();
                })))
                .child(div().flex_1())
                .child(cancel())
                .child(Button::new("save").primary().label("Save").on_click(
                    cx.listener(|this, _, window, cx| this.save(window, cx)),
                )),
        );
        super::sheet(form, footer, window)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_method_of_each_kind_must_stay() {
        let mut rejected = HashSet::new();
        assert_eq!(emptied(&rejected), None);
        let (what, mut names) = methods()[1].clone();
        let last = names.pop().unwrap();
        rejected.extend(names);
        assert_eq!(emptied(&rejected), None);
        rejected.insert(last);
        assert_eq!(emptied(&rejected), Some(what));
    }
}

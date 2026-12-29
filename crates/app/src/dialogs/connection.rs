//! How a tab's connection is protected.

use gpui_kit::{App, Context, Render, Window, component::WindowExt as _, div, prelude::*};
use shellhero_core::ssh::Security;

use super::{column, row};

struct Details {
    server: String,
    security: Security,
}

pub fn open(server: String, security: Security, window: &mut Window, cx: &mut App) {
    let view = cx.new(|_| Details { server, security });
    super::show("Connection details", 600., view, |_, window, cx| window.close_dialog(cx), window, cx);
}

impl Render for Details {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let s = &self.security;
        // Usually the same both ways.
        let both = |label: &'static str, sent: &str, received: &str| {
            let text = if sent == received { sent.into() } else { format!("{sent} (sent), {received} (received)") };
            fact(label, text)
        };
        column()
            .child(fact("Server", self.server.clone()))
            .child(fact("Post-quantum", if s.post_quantum() { "Yes" } else { "No" }.into()))
            .child(fact("Key exchange", s.kex.clone()))
            .child(both("Encryption", &s.sent.0, &s.received.0))
            .child(both("Integrity check", &s.sent.1, &s.received.1))
            .child(fact("Server key", s.server_key.clone()))
            .child(fact("Fingerprint", s.fingerprint.clone()))
    }
}

fn fact(label: &'static str, text: String) -> gpui_kit::Div {
    row(label, div().pt_0p5().text_sm().child(text))
}

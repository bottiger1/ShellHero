//! How a tab's connection is protected.

use gpui_kit::{App, Context, Render, Window, component::WindowExt as _, div, prelude::*};
use sshtabs_core::ssh::Security;

use super::{column, hint, row};

struct Details {
    server: String,
    security: Security,
}

pub fn open(server: String, security: Security, window: &mut Window, cx: &mut App) {
    let view = cx.new(|_| Details { server, security });
    super::show("Connection details", 600., view, |_, window, cx| window.close_dialog(cx), window, cx);
}

impl Render for Details {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = &self.security;
        let about = if s.post_quantum() {
            "The key exchange is post-quantum: recording this session now and breaking it later with a quantum computer does not work, as far as anyone knows."
        } else {
            "The key exchange is not post-quantum. The session is protected today, but someone who records it might read it once large quantum computers exist."
        };
        // Usually the same both ways.
        let both = |label: &'static str, sent: &str, received: &str| {
            let text = if sent == received { sent.into() } else { format!("{sent} (sent), {received} (received)") };
            fact(label, text)
        };
        column()
            .child(hint(about, cx))
            .child(fact("Server", self.server.clone()))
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

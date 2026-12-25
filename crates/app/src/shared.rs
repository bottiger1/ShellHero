//! What every part of the window shares: saved data, settings and the network runtime.

use gpui_kit::{App, BorrowAppContext as _, ClipboardItem, Global, SharedString};
use sshtabs_core::store::{Server, Settings, Store, Theme};
use tokio::runtime::Handle;

pub struct Shared {
    pub store: Store,
    pub runtime: Handle,
    /// Points added to the font size with Ctrl+plus and Ctrl+minus. Not saved.
    pub zoom: f32,
}

impl Global for Shared {}

impl Shared {
    pub fn get(cx: &App) -> &Self {
        cx.global::<Self>()
    }

    pub fn settings(cx: &App) -> &Settings {
        &Self::get(cx).store.settings
    }

    pub fn font_size(&self) -> f32 {
        (self.store.settings.font_size + self.zoom).clamp(5., 72.)
    }

    /// Changes saved data and writes it to disk. Everything that shows it is redrawn.
    pub fn change(cx: &mut App, f: impl FnOnce(&mut Store)) -> Result<(), String> {
        cx.update_global::<Self, _>(|shared, _| {
            f(&mut shared.store);
            shared.store.save().map_err(|e| format!("Could not save: {e}."))
        })
    }
}

/// The latest thing worth a word in the status line.
pub struct Notice(pub SharedString);

impl Global for Notice {}

/// Puts text on the clipboard and says so in the status line.
pub fn copy(text: String, cx: &mut App) {
    notice(format!("{} to the clipboard", amount("Copied", &text)), cx);
    cx.write_to_clipboard(ClipboardItem::new_string(text));
}

pub fn notice(text: String, cx: &mut App) {
    cx.set_global(Notice(text.into()));
}

/// Such as "Copied 3 lines".
pub fn amount(done: &str, text: &str) -> String {
    match (text.lines().count(), text.chars().count()) {
        (0 | 1, 1) => format!("{done} 1 character"),
        (0 | 1, n) => format!("{done} {n} characters"),
        (n, _) => format!("{done} {n} lines"),
    }
}

/// The theme a server uses, falling back to the global one.
pub fn theme_for(cx: &App, server: &Server) -> Theme {
    let store = &Shared::get(cx).store;
    store.theme_for(store.server(&server.id).unwrap_or(server))
}

#[cfg(test)]
mod tests {
    use super::amount;

    #[test]
    fn amounts_are_described() {
        assert_eq!(amount("Copied", "é"), "Copied 1 character");
        assert_eq!(amount("Copied", "héllo"), "Copied 5 characters");
        assert_eq!(amount("Pasted", "a\r\nb\n"), "Pasted 2 lines");
    }
}

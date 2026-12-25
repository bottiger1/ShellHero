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
    cx.set_global(Notice(copied(&text).into()));
    cx.write_to_clipboard(ClipboardItem::new_string(text));
}

fn copied(text: &str) -> String {
    match (text.lines().count(), text.chars().count()) {
        (0 | 1, 1) => "Copied 1 character to the clipboard".into(),
        (0 | 1, n) => format!("Copied {n} characters to the clipboard"),
        (n, _) => format!("Copied {n} lines to the clipboard"),
    }
}

/// The theme a server uses, falling back to the global one.
pub fn theme_for(cx: &App, server: &Server) -> Theme {
    let store = &Shared::get(cx).store;
    store.theme_for(store.server(&server.id).unwrap_or(server))
}

#[cfg(test)]
mod tests {
    use super::copied;

    #[test]
    fn copied_text_is_described() {
        assert_eq!(copied("é"), "Copied 1 character to the clipboard");
        assert_eq!(copied("héllo"), "Copied 5 characters to the clipboard");
        assert_eq!(copied("a\r\nb\n"), "Copied 2 lines to the clipboard");
    }
}

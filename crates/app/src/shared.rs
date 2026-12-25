//! What every part of the window shares: saved data, settings and the network runtime.

use gpui_kit::{App, BorrowAppContext as _, Global};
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

/// The theme a server uses, falling back to the global one.
pub fn theme_for(cx: &App, server: &Server) -> Theme {
    let store = &Shared::get(cx).store;
    store.theme_for(store.server(&server.id).unwrap_or(server))
}

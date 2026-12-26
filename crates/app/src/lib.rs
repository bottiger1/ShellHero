pub mod dialogs;
pub mod drag_out;
pub mod editing;
pub mod errors;
pub mod file_list;
pub mod files;
pub mod host_keys;
pub mod hotkeys;
pub mod icons;
pub mod key_list;
pub mod look;
pub mod overview;
pub mod platform;
pub mod shared;
pub mod tab;
pub mod terminal_view;
pub mod tunnels;
pub mod workspace;

use gpui_kit::{App, component::{WindowExt as _, notification::Notification}};

/// Shows a problem in the active window.
pub fn alert(text: &str, cx: &mut App) {
    let text = text.to_owned();
    cx.defer(move |cx| {
        if let Some(window) = cx.active_window() {
            let _ = window.update(cx, |_, window, cx| {
                window.push_notification(Notification::error(text), cx);
            });
        }
    });
}

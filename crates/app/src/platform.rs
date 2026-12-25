//! Small Windows calls GPUI has no equivalent for.

use gpui_kit::Window;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::{
    Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{
            IDYES, IsIconic, MB_ICONWARNING, MB_OK, MB_YESNO, MESSAGEBOX_RESULT, MESSAGEBOX_STYLE, MessageBoxW,
        },
    },
    core::{HSTRING, w},
};

pub fn is_minimized(window: &Window) -> bool {
    match HasWindowHandle::window_handle(window).map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(h)) => unsafe { IsIconic(HWND(h.hwnd.get() as *mut _)) }.as_bool(),
        _ => false,
    }
}

/// A plain Windows message, for when the app's own window is not open.
pub fn tell(text: &str) {
    message(text, MB_OK | MB_ICONWARNING);
}

/// Asks a yes or no question the same way.
pub fn ask(text: &str) -> bool {
    message(text, MB_YESNO | MB_ICONWARNING) == IDYES
}

fn message(text: &str, style: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    // SAFETY: both texts live until the call returns, and there is no owner window.
    unsafe { MessageBoxW(None, &HSTRING::from(text), w!("SshTabs"), style) }
}

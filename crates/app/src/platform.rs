//! Small Windows calls GPUI has no equivalent for.

use std::future::Future;

use gpui_kit::{Pixels, Point, Window};
use shellhero_core::{APP_NAME, term::Rgb};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::{
    Win32::{
        Foundation::{COLORREF, FILETIME, HWND, SYSTEMTIME},
        Graphics::Dwm::{
            DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWINDOWATTRIBUTE, DwmSetWindowAttribute,
        },
        System::{
            LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories},
            Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime},
        },
        UI::WindowsAndMessaging::{
            IDYES, IsIconic, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos, MB_ICONWARNING, MB_OK, MB_YESNO, MESSAGEBOX_RESULT, MESSAGEBOX_STYLE, MessageBoxW,
        },
    },
    core::HSTRING,
};

fn handle(window: &Window) -> Option<HWND> {
    match HasWindowHandle::window_handle(window).map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(h)) => Some(HWND(h.hwnd.get() as *mut _)),
        _ => None,
    }
}

/// From now on libraries asked for by name only come from the Windows folder, not from beside the
/// program. "build.rs" does the same for those that load before it starts.
pub fn load_only_from_windows() {
    // SAFETY: only changes where later calls look. Windows 10 always has it.
    let _ = unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) };
}

pub fn is_minimized(window: &Window) -> bool {
    handle(window).is_some_and(|h| unsafe { IsIconic(h) }.as_bool())
}

/// Puts the window's corner at this place on the screen. GPUI hears of the move at once, so it has
/// to happen while it is not in the middle of something.
pub fn move_window(window: &Window, to: Point<Pixels>) -> impl Future<Output = ()> + use<> {
    let (handle, scale) = (handle(window), window.scale_factor());
    async move {
        let Some(handle) = handle else { return };
        let (x, y) = ((f32::from(to.x) * scale) as i32, (f32::from(to.y) * scale) as i32);
        // SAFETY: a window that is gone is only an error.
        let _ = unsafe { SetWindowPos(handle, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE) };
    }
}

/// Windows 10 only knows light and dark, and ignores the colours.
pub fn color_title_bar(window: &Window, bar: Rgb, text: Rgb, dark: bool) {
    let Some(handle) = handle(window) else { return };
    let set = |what: DWMWINDOWATTRIBUTE, value: u32| {
        // SAFETY: each of these attributes is a 32-bit value, which is copied during the call.
        let _ = unsafe { DwmSetWindowAttribute(handle, what, (&raw const value).cast(), size_of::<u32>() as u32) };
    };
    let color = |c: Rgb| COLORREF(u32::from_le_bytes([c.0, c.1, c.2, 0])).0;
    set(DWMWA_USE_IMMERSIVE_DARK_MODE, dark.into());
    set(DWMWA_CAPTION_COLOR, color(bar));
    set(DWMWA_TEXT_COLOR, color(text));
}

/// A time in seconds since 1970, as the clock on this PC showed it.
pub fn local_time(seconds: u32) -> Option<String> {
    // Windows counts tenths of microseconds since 1601.
    let ticks = (u64::from(seconds) + 11_644_473_600) * 10_000_000;
    let file = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    // SAFETY: all of these live until the calls return.
    unsafe {
        FileTimeToSystemTime(&file, &mut utc).ok()?;
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).ok()?;
    }
    let t = local;
    Some(format!("{}-{:02}-{:02} {:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute))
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
    unsafe { MessageBoxW(None, &HSTRING::from(text), &HSTRING::from(APP_NAME), style) }
}

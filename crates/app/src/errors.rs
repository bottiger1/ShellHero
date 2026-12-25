//! A small log for finding out why the app misbehaved.
//!
//! It holds places in the code and problems reported by the drawing library. Nothing that could
//! carry a password, key, server name, typed text or terminal output goes in.

use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::Path,
    sync::Mutex,
};

use windows::Win32::System::SystemInformation::GetLocalTime;

const LIMIT: u64 = 256 * 1024;

struct Log(Mutex<File>);

impl Log {
    fn line(&self, text: &str) {
        // SAFETY: only fills in and returns a plain struct.
        let t = unsafe { GetLocalTime() };
        let time = format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
        );
        let mut file = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let _ = writeln!(file, "{time}  {text}");
    }
}

impl log::Log for Log {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() == log::Level::Error && m.target().starts_with("gpui_renderer")
    }

    fn log(&self, r: &log::Record) {
        if self.enabled(r.metadata()) {
            self.line(&format!("drawing: {}", r.args()));
        }
    }

    fn flush(&self) {}
}

/// Starts writing to `error.log` in this folder. Without a log the app works the same.
pub fn start(dir: &Path) {
    let path = dir.join("error.log");
    if fs::metadata(&path).is_ok_and(|m| m.len() > LIMIT) {
        let _ = fs::rename(&path, dir.join("error.old.log"));
    }
    let Ok(file) = OpenOptions::new().create(true).append(true).open(&path) else { return };
    let log: &'static Log = Box::leak(Box::new(Log(Mutex::new(file))));
    if log::set_logger(log).is_ok() {
        log::set_max_level(log::LevelFilter::Error);
    }
    std::panic::set_hook(Box::new(move |info| {
        // The message is left out, because it can quote the data that caused it.
        let place = info.location().map(ToString::to_string).unwrap_or_default();
        log.line(&format!("SshTabs {} failed at {place}", env!("CARGO_PKG_VERSION")));
    }));
}

#[cfg(test)]
mod tests {
    #[test]
    fn panics_are_logged_without_their_message() {
        let dir = std::env::temp_dir().join(format!("sshtabs-log-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        super::start(&dir);
        let _ = std::thread::spawn(|| panic!("hunter2")).join();
        let _ = std::panic::take_hook();
        let text = std::fs::read_to_string(dir.join("error.log")).unwrap();
        assert!(text.contains("errors.rs") && !text.contains("hunter2"), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

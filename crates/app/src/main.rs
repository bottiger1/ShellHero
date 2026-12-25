#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::{
    fs::{File, TryLockError},
    hash::{DefaultHasher, Hash as _, Hasher as _},
};

use gpui_kit::{App, Focusable as _, Bounds, WindowBounds, WindowOptions, component::Theme, prelude::*, px, size};
use sshtabs::{dialogs, errors, platform::{ask, tell}, shared::Shared, workspace::{self, Workspace}};
use sshtabs_core::store::{Drawing, Store, StoreError};

/// Opens the saved data, offering the previous copy when a file is damaged.
fn open_store() -> Option<Store> {
    let dir = Store::default_dir();
    let old = Store::old_dir().unwrap_or_else(|| dir.clone());
    loop {
        match Store::open_or_take_over(&dir, &old) {
            Ok(store) => return Some(store),
            Err(e @ StoreError::Damaged { backup: Some(_), .. }) => {
                let question = format!(
                    "{e}\n\nUse the copy from the previous save instead? The damaged file is kept beside it."
                );
                let StoreError::Damaged { file, .. } = &e else { unreachable!() };
                if !ask(&question) {
                    return None;
                }
                if let Err(e) = Store::restore_backup(file) {
                    tell(&format!("The copy could not be put back: {e}"));
                    return None;
                }
            }
            Err(e) => {
                tell(&format!("SshTabs cannot start: {e}\n\nRepair or move the file away, then try again."));
                return None;
            }
        }
    }
}

/// Two copies of the app would overwrite each other's saved servers.
fn only_copy() -> Option<File> {
    // Not beside the program, to keep that folder tidy. The name stands for the folder.
    let mut name = DefaultHasher::new();
    Store::default_dir().to_string_lossy().to_lowercase().hash(&mut name);
    let path = std::env::temp_dir().join(format!("SshTabs-{:016x}.lock", name.finish()));
    match File::create(&path).map(|file| (file.try_lock(), file)) {
        Ok((Ok(()), file)) => Some(file),
        Ok((Err(TryLockError::WouldBlock), _)) => {
            tell("SshTabs is already open.");
            None
        }
        Ok((Err(TryLockError::Error(e)), _)) | Err(e) => {
            tell(&format!("SshTabs cannot start, because it cannot use {}: {e}", path.display()));
            None
        }
    }
}

fn main() {
    let Some(_lock) = only_copy() else { return };
    errors::start(&Store::default_dir());
    let Some(mut store) = open_store() else { return };
    // Finds out now, rather than after something was typed.
    if let Err(e) = store.save() {
        tell(&format!(
            "SshTabs keeps its settings in a file beside the program, but it cannot write there: {e}\n\nMove SshTabs.exe to a folder of your own. Until then nothing you change is kept."
        ));
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build() {
        Ok(runtime) => runtime,
        Err(e) => return tell(&format!("SshTabs cannot start: {e}")),
    };
    if store.settings.drawing == Drawing::Cpu {
        gpui_renderer_d3d11::force_software_rendering();
    }
    let handle = runtime.handle().clone();
    gpui_kit::application().with_assets(sshtabs::icons::Icons).run(move |cx: &mut App| {
        gpui_kit::init(cx);
        workspace::init(cx);
        cx.set_global(Shared { store, runtime: handle, zoom: 0. });
        let bounds = Bounds::centered(None, size(px(1100.), px(700.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(480.), px(320.))),
            // The app has its own limits. GPUI's would keep the terminal at 30 frames per second.
            inactive_frame_interval: None,
            low_power_frame_interval: None,
            thermal_frame_interval: None,
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, |window, cx| {
            window.set_window_title("SshTabs");
            Theme::sync_system_appearance(Some(window), cx);
            window.observe_window_appearance(|window, cx| Theme::sync_system_appearance(Some(window), cx)).detach();
            let workspace = cx.new(|cx| Workspace::new(window, cx));
            let focus = workspace.focus_handle(cx);
            focus.focus(window, cx);
            if !Shared::settings(cx).import_offered {
                window.defer(cx, |window, cx| {
                    let offer = Shared::get(cx).store.servers.is_empty() && dialogs::import::available();
                    match Shared::change(cx, |store| store.settings.import_offered = true) {
                        Ok(()) if offer => dialogs::import::open(window, cx),
                        Ok(()) => {}
                        Err(e) => sshtabs::alert(&e, cx),
                    }
                });
            }
            workspace
        })
        .detach();
        cx.activate(true);
    });
}

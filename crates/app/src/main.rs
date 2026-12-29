#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::{
    fs::{File, TryLockError},
    hash::{DefaultHasher, Hash as _, Hasher as _},
};

use gpui_kit::{App, Bounds};
use shellhero::{dialogs, errors, hotkeys, platform::{self, ask, tell}, shared::Shared, workspace};
use shellhero_core::{
    APP_NAME,
    ssh::{known_hosts::OpenSshFile, sftp},
    store::{Drawing, Store, StoreError},
};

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
                tell(&format!("{APP_NAME} cannot start: {e}\n\nRepair or move the file away, then try again."));
                return None;
            }
        }
    }
}

/// Two copies of the app would overwrite each other's saved servers.
fn only_copy() -> Option<File> {
    // The name is still the former one, so that both versions cannot run in one folder.
    // Not beside the program, to keep that folder tidy. The name stands for the folder.
    let mut name = DefaultHasher::new();
    Store::default_dir().to_string_lossy().to_lowercase().hash(&mut name);
    let path = std::env::temp_dir().join(format!("SshTabs-{:016x}.lock", name.finish()));
    match File::create(&path).map(|file| (file.try_lock(), file)) {
        Ok((Ok(()), file)) => Some(file),
        Ok((Err(TryLockError::WouldBlock), _)) => {
            tell(&format!("{APP_NAME} is already open."));
            None
        }
        Ok((Err(TryLockError::Error(e)), _)) | Err(e) => {
            tell(&format!("{APP_NAME} cannot start, because it cannot use {}: {e}", path.display()));
            None
        }
    }
}

fn main() {
    platform::load_only_from_windows();
    let Some(_lock) = only_copy() else { return };
    errors::start(&Store::default_dir());
    let Some(mut store) = open_store() else { return };
    let ssh = OpenSshFile::default_path();
    if let Err(e) = store.take_over_host_keys(&ssh) {
        tell(&format!("The server keys you accepted before could not be read from {}: {e}\n\n{APP_NAME} will ask about each server again.", ssh.0.display()));
    }
    store.unlock_remembered();
    // Finds out now, rather than after something was typed.
    if let Err(e) = store.save() {
        tell(&format!(
            "{APP_NAME} keeps its settings in a file beside the program, but it cannot write there: {e}\n\nMove the program to a folder of your own. Until then nothing you change is kept."
        ));
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build() {
        Ok(runtime) => runtime,
        Err(e) => return tell(&format!("{APP_NAME} cannot start: {e}")),
    };
    if store.settings.drawing == Drawing::Cpu {
        gpui_renderer_d3d11::force_software_rendering();
    }
    let handle = runtime.handle().clone();
    gpui_kit::application().with_assets(shellhero::icons::Icons).run(move |cx: &mut App| {
        gpui_kit::init(cx);
        cx.set_global(Shared { store, runtime: handle, zoom: 0. });
        hotkeys::init(cx);
        let copying = |cx: &mut App| {
            let settings = Shared::settings(cx);
            sftp::limit_all(u64::from(settings.speed_limit) << 10);
            sftp::copy_at_once(settings.copy_at_once);
        };
        copying(cx);
        cx.observe_global::<Shared>(copying).detach();
        workspace::open_window(Bounds::centered(None, workspace::WINDOW, cx), None, cx, |workspace, window, cx| {
            workspace.update(cx, |workspace, cx| workspace.restore(window, cx));
            if !Shared::settings(cx).import_offered {
                window.defer(cx, |window, cx| {
                    let offer = Shared::get(cx).store.servers.is_empty() && dialogs::import::available();
                    match Shared::change(cx, |store| store.settings.import_offered = true) {
                        Ok(()) if offer => dialogs::import::open(window, cx),
                        Ok(()) => {}
                        Err(e) => shellhero::alert(&e, cx),
                    }
                });
            }
        });
        cx.activate(true);
    });
}

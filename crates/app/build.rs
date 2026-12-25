//! Puts Ghostty's DLL next to the programs cargo builds, so they start without setup.
use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=GHOSTTY_DIR");
    let dll = PathBuf::from(env::var_os("GHOSTTY_DIR").expect("GHOSTTY_DIR is set in .cargo/config.toml"))
        .join("bin/ghostty-vt.dll");
    println!("cargo:rerun-if-changed={}", dll.display());
    let target = env::var_os("CARGO_TARGET_DIR").map_or_else(
        || PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("../../target"),
        PathBuf::from,
    );
    let profile = target.join(env::var("PROFILE").unwrap());
    for dir in [profile.clone(), profile.join("examples"), profile.join("deps")] {
        fs::create_dir_all(&dir).expect("create output folder");
        fs::copy(&dll, dir.join("ghostty-vt.dll")).expect("copy ghostty-vt.dll; run scripts/fetch-ghostty.ps1 first");
    }
}

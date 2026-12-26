//! Puts Ghostty's DLL next to the programs cargo builds, so they start without setup, and the icon into them.
use std::{env, fs, path::PathBuf};

/// The icon as the resource file a linker takes, so that no resource compiler is needed.
fn icon_resource(ico: &[u8]) -> Vec<u8> {
    fn add(out: &mut Vec<u8>, kind: u16, name: u16, data: &[u8]) {
        out.extend((data.len() as u32).to_le_bytes());
        out.extend(32u32.to_le_bytes());
        // Both are numbers, not names. Then two bytes for flags and the language.
        for part in [0xffff, kind, 0xffff, name, 0, 0, 0x1010, 0x0409, 0, 0, 0, 0] {
            out.extend(u16::to_le_bytes(part));
        }
        out.extend(data);
        out.resize(out.len().next_multiple_of(4), 0);
    }
    let number = |at: usize| u32::from_le_bytes(ico[at..at + 4].try_into().unwrap()) as usize;
    let mut out = Vec::new();
    add(&mut out, 0, 0, &[]);
    out[20..].fill(0);
    let mut group = ico[..6].to_vec();
    for i in 0..u16::from_le_bytes([ico[4], ico[5]]) {
        let entry = 6 + 16 * usize::from(i);
        let (size, at) = (number(entry + 8), number(entry + 12));
        add(&mut out, 3, i + 1, &ico[at..at + size]);
        group.extend(&ico[entry..entry + 12]);
        group.extend((i + 1).to_le_bytes());
    }
    // Windows and the window's own icon take number 1.
    add(&mut out, 14, 1, &group);
    out
}

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    let resource = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("icon.res");
    fs::write(&resource, icon_resource(&fs::read("assets/icon.ico").expect("read the icon"))).expect("write the icon");
    println!("cargo:rustc-link-arg-bins={}", resource.display());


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

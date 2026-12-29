# ShellHero

A simple tabbed SSH client for Windows, made to replace putty-nd. The terminal is Ghostty's.

- Saved servers in folders you can drag into any order, with automatic login by password or OpenSSH key
- Tabs that can be dragged into any order or into their own window, and reopened at the next start
- Local, remote and SOCKS tunnels, started and stopped per tab, with one page that lists them all
- Post-quantum encryption when the server has it: prefer, require or off, per server
- Encryption methods can be rejected by name
- Defaults for new servers, and quick connect without saving
- Address, ping and packet loss in the status line
- Files on the server (SFTP): browse, upload, download, pause, speed limits, drag and drop, bookmarks, and editing in your own editor
- A list of accepted server keys, with clean-up of unused ones
- Keeps private keys: makes them, takes over OpenSSH and PuTTY .ppk files, and exports them for OpenSSH
- An optional master password for saved passwords and keys
- Imports servers from putty-nd without changing it
- Colour themes for the whole program, frame rate limits, drawing with the graphics card or the CPU

## Build

Needs Rust (the version in `rust-toolchain.toml` is fetched by rustup) and the Visual Studio C++ build tools.

    powershell -ExecutionPolicy Bypass -File scripts\build.ps1

The result is one file, `dist\ShellHero\ShellHero.exe`. It can be copied anywhere you may write.
Building again replaces only that file, not the saved servers beside it. If ShellHero is running, the old
program is kept as `ShellHero.old.exe` until the next build.

## Where things are kept

| What | Where |
|---|---|
| Servers, settings, themes, accepted server keys | `ShellHero.json` beside the program, with the previous copy in `ShellHero.json.bak` |
| Errors, if there were any | `ShellHero.log` beside the program |
| New and converted keys | `%USERPROFILE%\.ssh` |

Passwords and private keys are encrypted by Windows for your account, so they cannot be read on another
PC. Set a master password (Settings > Login) to take them with you: then copying `ShellHero.json` along
with the program is enough. A forgotten master password cannot be recovered.

The program was called SshTabs before. A `SshTabs.json` beside it is taken over at the first start and left
as it is.

The first version kept its files in `%APPDATA%\SshTabs`. They are taken over at the first start and left
where they are. The same goes for what `%USERPROFILE%\.ssh\known_hosts` says about the saved servers.

## Try it without a server

    cargo run --release --example demo_server -- C:\some\empty\folder

Then copy `ShellHero.exe` into that folder and start it with `APPDATA` and `USERPROFILE` set to the folder.

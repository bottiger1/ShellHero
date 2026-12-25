# SshTabs

A simple tabbed SSH client for Windows, made to replace putty-nd. The terminal is Ghostty's.

- Saved servers in folders, with automatic login by password or OpenSSH key
- Local, remote and SOCKS tunnels, started and stopped per tab
- Post-quantum encryption when the server has it: prefer, require or off, per server
- Makes keys and converts PuTTY's .ppk files
- Imports servers from putty-nd without changing it
- Colour themes, frame rate limits, drawing with the graphics card or the CPU

## Build

Needs Rust (the version in `rust-toolchain.toml` is fetched by rustup) and the Visual Studio C++ build tools.

    powershell -ExecutionPolicy Bypass -File scripts\build.ps1

The result is in `dist\SshTabs`. Keep the .exe and the .dll together.

## Where things are kept

| What | Where |
|---|---|
| Servers, settings, themes, error log | `%APPDATA%\SshTabs` |
| Trusted server keys | `%USERPROFILE%\.ssh\known_hosts`, shared with OpenSSH |
| New and converted keys | `%USERPROFILE%\.ssh` |

Passwords are encrypted by Windows for your account, so they cannot be read on another PC.

## Try it without a server

    cargo run --release --example demo_server -- C:\some\empty\folder

Then start the app with `APPDATA` and `USERPROFILE` set to that folder.

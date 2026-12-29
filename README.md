<div align="center">

# ShellHero

**An opinionated, clean, tabbed PuTTY and WinSCP replacement.**

Terminal, files and tunnels for your SSH servers, in one small program. No install needed. Windows only for now.

[Features](#features) · [Build](#build) · [Try it without a server](#try-it-without-a-server)

<img src="docs/images/shell.png" width="900" alt="ShellHero with a shell on a server, and other servers in tabs">

</div>

## Why

- **One program, not two.** The terminal and the files of a server are tabs side by side, with the same saved login.
- **No install needed.** Download one `.exe` and run it. Your servers and settings are saved in one file next to it,
  `ShellHero.json`.
- **A real terminal.** It is built on [Ghostty](https://ghostty.org)'s terminal engine and drawn by the graphics card.
- **Secure without a manual.** Post-quantum encryption is used whenever the server has it, and saved passwords are always encrypted.

## Features

### Servers and tabs

- Saved servers in folders, with search and login by password or key
- Tabs you can drag into any order, into their own window and back, without disconnecting
- Lock a tab, reopen your tabs at the next start, or reconnect by itself when a connection drops
- Quick connect to an address without saving it

<img src="docs/images/servers.png" width="900" alt="Saved servers in folders">

### Files

- Browse, upload, download, rename, delete and change permissions over SFTP
- Drag files in from Explorer and out to it
- Edit a file in your own editor, and it is uploaded each time you save
- Progress, pause and speed limits for transfers, and bookmarks for folders

<img src="docs/images/files.png" width="900" alt="The files on a server, beside a terminal of the same server">

### Tunnels

- Local, remote and SOCKS tunnels, started with the connection or by hand
- One page lists them all and says why one failed

<img src="docs/images/tunnels.png" width="900" alt="An active tunnel, and a failed one with the reason">

### Keys and security

- Make keys, add OpenSSH and PuTTY `.ppk` ones, and export them for OpenSSH
- Prefer, require or turn off post-quantum encryption per server, and reject single methods by name
- See every server key you accepted, and clean up unused ones
- An optional master password, so that your servers can move to another PC with you

### Look and feel

- Colour themes for the whole program, which you can edit
- Hotkeys you can change
- Address, ping and packet loss always in view
- Frame rate limits for the background and for battery, and drawing by the CPU if you prefer

### Coming from putty-nd

Your servers, folders, tunnels and keys can be imported. Nothing in PuTTY is changed.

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

## License

[MIT](LICENSE). The two changed GPUI libraries in `vendor` stay under the Apache License 2.0. The licenses of
all libraries in the program are in its About window.
